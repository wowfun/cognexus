import { isComposingKeyEvent } from "./vendor/pretty-aui/core/dom.js";
import { createIcon } from "./ui/icons.js";
import {
  DEFAULT_WEB_SEARCH_SELECTED_ID,
  DEFAULT_WEB_SEARCH_SOURCES,
  type WebSearchSource,
} from "./types.js";

const BUILTIN_DEFAULTS = new Map<string, WebSearchSource>(
  DEFAULT_WEB_SEARCH_SOURCES.map((source) => [source.id, source]),
);

export function validateWebSearchTemplate(rawTemplate: string): string | null {
  const trimmed = rawTemplate.trim();
  if (!trimmed) {
    return "Enter a URL template containing %s.";
  }
  if (trimmed.length > 1024) {
    return "Keep the URL template within 1024 characters.";
  }
  if (/[\u0000-\u0020\u007f]/.test(trimmed)) {
    return "Remove spaces and control characters from the URL template.";
  }
  const schemeMatch = /^(https?:\/\/)(.*)$/i.exec(trimmed);
  if (!schemeMatch) {
    return "Start the URL template with https:// or http://.";
  }
  const rest = schemeMatch[2]!;
  const slashIdx = rest.search(/[/?#]/);
  const authority = slashIdx >= 0 ? rest.slice(0, slashIdx) : rest;
  const tail = slashIdx >= 0 ? rest.slice(slashIdx) : "";
  if (
    !authority ||
    authority.startsWith(":") ||
    authority.includes("@") ||
    authority.includes("%s")
  ) {
    return "Include a fixed host domain before %s.";
  }
  if (!tail.includes("%s")) {
    return "Include %s in the URL path or query where the search term belongs.";
  }
  try {
    const parsed = new URL(trimmed.replaceAll("%s", "cnx"));
    if (
      (parsed.protocol !== "https:" && parsed.protocol !== "http:") ||
      !parsed.hostname ||
      parsed.hostname.startsWith(".") ||
      parsed.hostname.endsWith(".") ||
      parsed.hostname.includes("..") ||
      parsed.port === "0"
    ) {
      return "Include a fixed host domain before %s.";
    }
  } catch {
    return "Include a fixed host domain before %s.";
  }
  return null;
}

export function normalizeWebSearchState(
  rawSources?: readonly WebSearchSource[],
  rawSelectedId?: string,
): { sources: WebSearchSource[]; selectedId: string } {
  const out: WebSearchSource[] = DEFAULT_WEB_SEARCH_SOURCES.map((s) => ({ ...s }));
  const indexById = new Map<string, number>([
    ["google", 0],
    ["wikipedia", 1],
  ]);

  if (rawSources) {
    for (let i = 0; i < rawSources.length; i += 1) {
      const candidate = rawSources[i]!;
      const name = candidate.name.trim();
      const urlTemplate = candidate.url_template.trim();
      if (!name || validateWebSearchTemplate(urlTemplate) !== null) {
        continue;
      }
      const cleanId =
        candidate.id
          .trim()
          .toLowerCase()
          .replace(/[^a-z0-9_-]/g, "") || `custom-${i + 1}`;
      const existingPos = indexById.get(cleanId);
      if (
        existingPos !== undefined &&
        existingPos < 2 &&
        (cleanId === "google" || cleanId === "wikipedia")
      ) {
        out[existingPos] = {
          id: cleanId,
          name,
          url_template: urlTemplate,
          builtin: true,
        };
        continue;
      }
      let uniqueId = cleanId;
      let suffix = 2;
      while (indexById.has(uniqueId)) {
        uniqueId = `${cleanId}-${suffix}`;
        suffix += 1;
      }
      indexById.set(uniqueId, out.length);
      out.push({
        id: uniqueId,
        name,
        url_template: urlTemplate,
        builtin: false,
      });
    }
  }

  const trimmedSelected = rawSelectedId?.trim() ?? "";
  const selectedId = out.some((s) => s.id === trimmedSelected)
    ? trimmedSelected
    : DEFAULT_WEB_SEARCH_SELECTED_ID;
  return { sources: out, selectedId };
}

export interface MountedWebSearchControl {
  readonly select: HTMLSelectElement;
  readonly button: HTMLButtonElement;
  update(
    sources: readonly WebSearchSource[],
    selectedId: string,
    hasQuery: boolean,
    disabled?: boolean,
  ): void;
}

export function mountWebSearchControl(
  host: HTMLElement,
  options: {
    readonly onSelectSource: (sourceId: string) => void;
    readonly onQuery: (sourceId: string) => void;
  },
): MountedWebSearchControl {
  const doc = host.ownerDocument;
  const group = doc.createElement("div");
  group.className = "cnx-web-search";
  group.dataset["cnxWebSearch"] = "true";
  group.setAttribute("role", "group");
  group.setAttribute("aria-label", "Online search");

  const pickerWrap = doc.createElement("div");
  pickerWrap.className = "cnx-web-search__picker";

  const labelSpan = doc.createElement("span");
  labelSpan.setAttribute("aria-hidden", "true");

  const select = doc.createElement("select");
  select.dataset["auiFocusSuppress"] = "true";
  select.dataset["cnxWebSearchSelect"] = "true";
  select.setAttribute("data-tauri-drag-region", "false");
  select.setAttribute("aria-label", "Online search source");

  pickerWrap.append(
    labelSpan,
    createIcon({ doc, name: "chevron-down", size: 12 }),
    select,
  );

  const queryBtn = doc.createElement("button");
  queryBtn.type = "button";
  queryBtn.className = "cnx-web-search__submit";
  queryBtn.dataset["cnxWebSearchSubmit"] = "true";
  queryBtn.setAttribute("data-tauri-drag-region", "false");
  queryBtn.append(createIcon({ doc, name: "search", size: 13 }));

  group.append(pickerWrap, queryBtn);
  host.append(group);

  let currentSources: readonly WebSearchSource[] = DEFAULT_WEB_SEARCH_SOURCES;
  let currentSelectedId = DEFAULT_WEB_SEARCH_SELECTED_ID;
  let renderedOptionsSignature = "";

  const syncLabels = (): void => {
    const active =
      currentSources.find((s) => s.id === currentSelectedId) ??
      currentSources[0] ??
      DEFAULT_WEB_SEARCH_SOURCES[0]!;
    currentSelectedId = active.id;
    labelSpan.textContent = active.name;
    select.value = active.id;
    select.title = `Online search source: ${active.name}`;
    const btnLabel = `Search online with ${active.name}`;
    queryBtn.setAttribute("aria-label", btnLabel);
    queryBtn.title = btnLabel;
  };

  // Selecting a source in the dropdown NEVER opens the browser; it only updates the active engine.
  select.addEventListener("change", () => {
    if (!select.value || select.value === currentSelectedId) return;
    currentSelectedId = select.value;
    syncLabels();
    options.onSelectSource(currentSelectedId);
  });

  // Only an explicit click/activation on the query button launches the local browser.
  queryBtn.addEventListener("click", () => {
    options.onQuery(currentSelectedId);
  });

  return {
    select,
    button: queryBtn,
    update(sources, selectedId, hasQuery, disabled = false) {
      currentSources = sources.length > 0 ? sources : DEFAULT_WEB_SEARCH_SOURCES;
      currentSelectedId = currentSources.some((s) => s.id === selectedId)
        ? selectedId
        : currentSources[0]!.id;
      const nextSignature = currentSources
        .map((source) => `${source.id}\u0000${source.name}`)
        .join("\n");
      if (nextSignature !== renderedOptionsSignature) {
        renderedOptionsSignature = nextSignature;
        const optionNodes = currentSources.map((source) => {
          const opt = doc.createElement("option");
          opt.value = source.id;
          opt.textContent = source.name;
          return opt;
        });
        select.replaceChildren(...optionNodes);
      }
      select.disabled = disabled;
      queryBtn.disabled = disabled;
      queryBtn.dataset["empty"] = hasQuery ? "false" : "true";
      syncLabels();
    },
  };
}

let settingsIdCounter = 0;

export function mountWebSearchSettings(
  slotHost: HTMLElement,
  options: {
    readonly getSources: () => readonly WebSearchSource[];
    readonly getSelectedId: () => string;
    readonly onSave: (
      nextSources: readonly WebSearchSource[],
      nextSelectedId?: string,
    ) => Promise<void>;
    readonly onLayoutChange: () => void;
  },
): void {
  const doc = slotHost.ownerDocument;
  const uid = ++settingsIdCounter;
  const nameInputId = `cnx-web-source-name-${uid}`;
  const urlInputId = `cnx-web-source-url-${uid}`;
  const hintId = `cnx-web-source-hint-${uid}`;
  const errorId = `cnx-web-source-error-${uid}`;

  const section = doc.createElement("div");
  section.className = "cnx-web-settings";
  section.dataset["cnxWebSearchSettings"] = "true";

  const headerRow = doc.createElement("div");
  headerRow.className = "cnx-web-settings__header";

  const textWrap = doc.createElement("div");
  textWrap.className = "aui-shortcut-settings__setting-text";

  const titleEl = doc.createElement("div");
  titleEl.className = "aui-shortcut-settings__setting-title";
  titleEl.textContent = "Web search sources";

  const descEl = doc.createElement("p");
  descEl.className = "aui-shortcut-settings__setting-description";
  descEl.textContent =
    "Use %s as the query placeholder · opens Chrome when available";

  textWrap.append(titleEl, descEl);

  const addBtn = doc.createElement("button");
  addBtn.type = "button";
  addBtn.className = "cnx-settings-btn";
  addBtn.dataset["cnxAddWebSource"] = "true";
  addBtn.append(
    createIcon({ doc, name: "plus", size: 12 }),
    doc.createTextNode("Add source"),
  );

  headerRow.append(textWrap, addBtn);

  const listEl = doc.createElement("ul");
  listEl.className = "cnx-web-sources";
  listEl.setAttribute("role", "list");

  const form = doc.createElement("form");
  form.className = "cnx-web-source-form";
  form.dataset["cnxWebSourceForm"] = "true";
  form.noValidate = true;
  form.hidden = true;

  const hintEl = doc.createElement("p");
  hintEl.id = hintId;
  hintEl.className = "cnx-web-source-form__hint";
  hintEl.textContent =
    "Format: https://example.com/search?q=%s (%s is replaced with the search query)";

  const fieldsRow = doc.createElement("div");
  fieldsRow.className = "cnx-web-source-form__fields";

  const nameLabel = doc.createElement("label");
  nameLabel.className = "aui-sr-only";
  nameLabel.htmlFor = nameInputId;
  nameLabel.textContent = "Source name";

  const nameInput = doc.createElement("input");
  nameInput.id = nameInputId;
  nameInput.type = "text";
  nameInput.maxLength = 48;
  nameInput.autocomplete = "off";
  nameInput.placeholder = "Name (e.g. GitHub)";
  nameInput.dataset["auiFocusSuppress"] = "true";
  nameInput.dataset["cnxWebSourceName"] = "true";
  nameInput.setAttribute("aria-invalid", "false");

  const urlLabel = doc.createElement("label");
  urlLabel.className = "aui-sr-only";
  urlLabel.htmlFor = urlInputId;
  urlLabel.textContent = "Search URL template with %s";

  const urlInput = doc.createElement("input");
  urlInput.id = urlInputId;
  urlInput.type = "url";
  urlInput.maxLength = 1024;
  urlInput.autocomplete = "off";
  urlInput.spellcheck = false;
  urlInput.placeholder = "https://github.com/search?q=%s";
  urlInput.dataset["auiFocusSuppress"] = "true";
  urlInput.dataset["cnxWebSourceUrl"] = "true";
  urlInput.setAttribute("aria-describedby", hintId);
  urlInput.setAttribute("aria-invalid", "false");

  fieldsRow.append(nameLabel, nameInput, urlLabel, urlInput);

  const errorEl = doc.createElement("p");
  errorEl.id = errorId;
  errorEl.className = "cnx-web-source-form__error";
  errorEl.dataset["cnxWebSourceError"] = "true";
  errorEl.hidden = true;

  const actionsRow = doc.createElement("div");
  actionsRow.className = "cnx-web-source-form__actions";

  const cancelBtn = doc.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "cnx-settings-btn";
  cancelBtn.dataset["cnxCancelWebSource"] = "true";
  cancelBtn.textContent = "Cancel";

  const saveBtn = doc.createElement("button");
  saveBtn.type = "submit";
  saveBtn.className = "cnx-settings-btn cnx-settings-btn--primary";
  saveBtn.dataset["cnxSaveWebSource"] = "true";
  saveBtn.textContent = "Save source";

  actionsRow.append(cancelBtn, saveBtn);
  form.append(hintEl, fieldsRow, errorEl, actionsRow);
  section.append(headerRow, listEl, form);
  slotHost.append(section);

  let editingSourceId: string | null = null;
  let saving = false;
  let nameTouched = false;
  let urlTouched = false;
  let openerBtn: HTMLButtonElement | null = null;

  const setValidationError = (
    message: string | null,
    field: "name" | "url" | null,
  ): void => {
    const nameInvalid = field === "name" && message !== null;
    const urlInvalid = field === "url" && message !== null;
    nameInput.setAttribute("aria-invalid", nameInvalid ? "true" : "false");
    urlInput.setAttribute("aria-invalid", urlInvalid ? "true" : "false");
    if (message) {
      errorEl.textContent = message;
      errorEl.hidden = false;
      if (nameInvalid) {
        nameInput.setAttribute("aria-describedby", errorId);
        urlInput.setAttribute("aria-describedby", hintId);
      } else {
        nameInput.removeAttribute("aria-describedby");
        urlInput.setAttribute("aria-describedby", `${hintId} ${errorId}`);
      }
    } else {
      errorEl.textContent = "";
      errorEl.hidden = true;
      nameInput.removeAttribute("aria-describedby");
      urlInput.setAttribute("aria-describedby", hintId);
    }
    options.onLayoutChange();
  };

  const validateCurrentInputs = (): {
    error: string | null;
    field: "name" | "url" | null;
  } => {
    if (!nameInput.value.trim()) {
      return { error: "Enter a name for the search source.", field: "name" };
    }
    const urlErr = validateWebSearchTemplate(urlInput.value);
    if (urlErr) {
      return { error: urlErr, field: "url" };
    }
    return { error: null, field: null };
  };

  const closeForm = (restoreFocus = false): void => {
    form.hidden = true;
    editingSourceId = null;
    nameTouched = false;
    urlTouched = false;
    addBtn.disabled = saving;
    setValidationError(null, null);
    if (restoreFocus) {
      (openerBtn && openerBtn.isConnected ? openerBtn : addBtn).focus({
        preventScroll: true,
      });
    }
    openerBtn = null;
    options.onLayoutChange();
  };

  const openForm = (
    source: WebSearchSource | null,
    trigger: HTMLButtonElement,
  ): void => {
    openerBtn = trigger;
    editingSourceId = source ? source.id : null;
    nameTouched = false;
    urlTouched = false;
    nameInput.value = source ? source.name : "";
    urlInput.value = source ? source.url_template : "";
    setValidationError(null, null);
    form.hidden = false;
    addBtn.disabled = true;
    options.onLayoutChange();
    (source ? urlInput : nameInput).focus();
    if (source) {
      urlInput.select();
    }
  };

  const renderSourceRows = (): void => {
    const sources = options.getSources();
    listEl.replaceChildren();
    for (const source of sources) {
      const li = doc.createElement("li");
      li.className = "cnx-web-sources__item";
      li.dataset["sourceId"] = source.id;

      const meta = doc.createElement("div");
      meta.className = "cnx-web-sources__meta";

      const nameSpan = doc.createElement("span");
      nameSpan.className = "cnx-web-sources__name";
      nameSpan.textContent = source.name;

      const urlCode = doc.createElement("code");
      urlCode.className = "cnx-web-sources__url";
      urlCode.textContent = source.url_template;

      meta.append(nameSpan, urlCode);

      const actions = doc.createElement("div");
      actions.className = "cnx-web-sources__actions";

      const editBtn = doc.createElement("button");
      editBtn.type = "button";
      editBtn.className = "cnx-web-sources__icon-btn";
      editBtn.dataset["cnxEditWebSource"] = source.id;
      editBtn.disabled = saving;
      editBtn.setAttribute("aria-label", `Edit ${source.name}`);
      editBtn.title = `Edit ${source.name}`;
      editBtn.append(createIcon({ doc, name: "edit", size: 12 }));
      editBtn.addEventListener("click", () => openForm(source, editBtn));
      actions.append(editBtn);

      const builtinDefault = BUILTIN_DEFAULTS.get(source.id);
      if (builtinDefault) {
        const isModified =
          source.name !== builtinDefault.name ||
          source.url_template !== builtinDefault.url_template;
        if (isModified) {
          const resetBtn = doc.createElement("button");
          resetBtn.type = "button";
          resetBtn.className = "cnx-web-sources__icon-btn";
          resetBtn.dataset["cnxResetWebSource"] = source.id;
          resetBtn.disabled = saving;
          resetBtn.setAttribute("aria-label", `Reset ${builtinDefault.name}`);
          resetBtn.title = `Reset ${builtinDefault.name}`;
          resetBtn.append(createIcon({ doc, name: "undo", size: 12 }));
          resetBtn.addEventListener("click", () => {
            const next = options
              .getSources()
              .map((s) => (s.id === source.id ? { ...builtinDefault } : s));
            void persistSources(next);
          });
          actions.append(resetBtn);
        }
      } else {
        const removeBtn = doc.createElement("button");
        removeBtn.type = "button";
        removeBtn.className = "cnx-web-sources__icon-btn";
        removeBtn.dataset["cnxRemoveWebSource"] = source.id;
        removeBtn.disabled = saving;
        removeBtn.setAttribute("aria-label", `Remove ${source.name}`);
        removeBtn.title = `Remove ${source.name}`;
        removeBtn.append(createIcon({ doc, name: "close", size: 12 }));
        removeBtn.addEventListener("click", () => {
          if (editingSourceId === source.id) {
            closeForm(false);
          }
          const next = options
            .getSources()
            .filter((s) => s.id !== source.id);
          void persistSources(next);
        });
        actions.append(removeBtn);
      }

      li.append(meta, actions);
      listEl.append(li);
    }
    options.onLayoutChange();
  };

  const persistSources = async (
    nextSources: readonly WebSearchSource[],
    nextSelectedId?: string,
  ): Promise<boolean> => {
    if (saving) return false;
    saving = true;
    saveBtn.disabled = true;
    cancelBtn.disabled = true;
    renderSourceRows();
    try {
      await options.onSave(nextSources, nextSelectedId);
      return true;
    } catch {
      return false;
    } finally {
      saving = false;
      saveBtn.disabled = false;
      cancelBtn.disabled = false;
      addBtn.disabled = !form.hidden;
      renderSourceRows();
    }
  };

  addBtn.addEventListener("click", () => openForm(null, addBtn));
  cancelBtn.addEventListener("click", () => closeForm(true));

  nameInput.addEventListener("blur", () => {
    if (!nameInput.value) return;
    nameTouched = true;
    const { error, field } = validateCurrentInputs();
    if (field === "name") setValidationError(error, field);
  });
  urlInput.addEventListener("blur", () => {
    if (!urlInput.value) return;
    urlTouched = true;
    const { error, field } = validateCurrentInputs();
    if (field === "url") setValidationError(error, field);
  });
  const clearFixedValidationOnInput = (): void => {
    if (errorEl.hidden) return;
    const { error, field } = validateCurrentInputs();
    if (!error) {
      setValidationError(null, null);
    } else if (
      (field === "name" && nameTouched) ||
      (field === "url" && urlTouched)
    ) {
      setValidationError(error, field);
    }
  };
  nameInput.addEventListener("input", clearFixedValidationOnInput);
  urlInput.addEventListener("input", clearFixedValidationOnInput);

  form.addEventListener("keydown", (event) => {
    if (isComposingKeyEvent(event)) return;
    if (
      event.key === "Escape" &&
      !event.ctrlKey &&
      !event.altKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      event.preventDefault();
      event.stopPropagation();
      closeForm(true);
    }
  });

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (saving) return;
    nameTouched = true;
    urlTouched = true;
    const { error, field } = validateCurrentInputs();
    if (error) {
      setValidationError(error, field);
      (field === "name" ? nameInput : urlInput).focus();
      return;
    }

    const cleanName = nameInput.value.trim();
    const cleanUrl = urlInput.value.trim();
    const current = [...options.getSources()];

    let targetId = editingSourceId;
    let nextSources: WebSearchSource[];
    if (editingSourceId !== null) {
      nextSources = current.map((s) =>
        s.id === editingSourceId
          ? { ...s, name: cleanName, url_template: cleanUrl }
          : s,
      );
    } else {
      const slugBase =
        cleanName
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, "-")
          .replace(/^-+|-+$/g, "")
          .slice(0, 32) || "source";
      let candidateId = slugBase;
      let n = 2;
      while (current.some((s) => s.id === candidateId)) {
        candidateId = `${slugBase}-${n}`;
        n += 1;
      }
      targetId = candidateId;
      nextSources = [
        ...current,
        {
          id: candidateId,
          name: cleanName,
          url_template: cleanUrl,
          builtin: false,
        },
      ];
    }

    const selectAfterSave =
      editingSourceId === null ? (targetId ?? undefined) : options.getSelectedId();
    void persistSources(nextSources, selectAfterSave).then((ok) => {
      if (ok) {
        closeForm(true);
      }
    });
  });

  renderSourceRows();
}
