import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { Copy, Download, Loader2, Pencil, Plus, Search, Trash2 } from 'lucide-solid';
import { libraryApi, variablesApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { toast } from '../lib/toast.js';
import { copyText } from '../lib/clipboard.js';
import Modal from './Modal.jsx';
import Confirm from './Confirm.jsx';
import BulkDeleteModal from './BulkDeleteModal.jsx';

const VAR_TYPES = ['string', 'list', 'json', 'file'];

function valueText(v) {
  if (typeof v === 'string') return v;
  if (v === null || v === undefined) return '';
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}

function parseValueForType(varType, rawText, originalValue, baselineText) {
  if (baselineText !== undefined && rawText === baselineText) {
    return { ok: true, value: originalValue };
  }
  if (varType === 'json') {
    const trimmed = rawText.trim();
    if (!trimmed) return { ok: false, error: 'JSON value cannot be empty' };
    try {
      return { ok: true, value: JSON.parse(trimmed) };
    } catch (err) {
      return { ok: false, error: `Invalid JSON: ${err.message}` };
    }
  }
  if (varType === 'list') {
    const trimmed = rawText.trim();
    if (!trimmed) return { ok: true, value: [] };
    if (trimmed.startsWith('[')) {
      try {
        const parsed = JSON.parse(trimmed);
        if (!Array.isArray(parsed)) {
          return { ok: false, error: 'List JSON value must be an array' };
        }
        return { ok: true, value: parsed };
      } catch (err) {
        return { ok: false, error: `Invalid list JSON: ${err.message}` };
      }
    }
    const items = rawText
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
    return { ok: true, value: items };
  }
  return { ok: true, value: rawText };
}

function typeBadgeStyle(varType) {
  switch (varType) {
    case 'file':
      return { color: 'var(--accent)', 'background-color': 'rgba(59, 130, 246, 0.14)' };
    case 'json':
      return { color: 'var(--warning)', 'background-color': 'rgba(245, 158, 11, 0.14)' };
    case 'list':
      return { color: 'var(--purple)', 'background-color': 'rgba(168, 85, 247, 0.14)' };
    default:
      return { color: 'var(--text-muted)', 'background-color': 'var(--surface-2)' };
  }
}

function scopeBadge(row, domainMap) {
  const v = row.variable;
  if (v.host_id != null) {
    return {
      label: row.host_label ? `Host: ${row.host_label}` : `Host #${v.host_id}`,
      style: { color: 'var(--accent)', 'background-color': 'rgba(59, 130, 246, 0.12)' },
    };
  }
  if (v.ad_domain_id != null) {
    const name = row.domain_name || domainMap.get(v.ad_domain_id) || `Domain #${v.ad_domain_id}`;
    return {
      label: name,
      style: { color: 'var(--purple)', 'background-color': 'rgba(168, 85, 247, 0.12)' },
    };
  }
  return {
    label: 'Global',
    style: { color: 'var(--text-muted)', 'background-color': 'var(--surface-2)' },
  };
}

function emptyDraft() {
  return { key: '', value: '', var_type: 'string', ad_domain_id: '' };
}

export function VariablesPanel(props) {
  const live = useLive();

  const [rows, setRows] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [filter, setFilter] = createSignal('all'); // 'all' | 'global' | String(domainId)
  const [search, setSearch] = createSignal('');

  const [adding, setAdding] = createSignal(false);
  const [draft, setDraft] = createSignal(emptyDraft());
  const [savingAdd, setSavingAdd] = createSignal(false);

  const [editing, setEditing] = createSignal(null); // { id, key, originalKey, text, baseline, originalValue, var_type, host_id, ad_domain_id }
  const [savingEdit, setSavingEdit] = createSignal(false);

  const [overwriteConfirm, setOverwriteConfirm] = createSignal(null); // { title, message, onProceed }
  const [deleteTarget, setDeleteTarget] = createSignal(null); // { id, key }

  const [importOpen, setImportOpen] = createSignal(false);
  const [libVars, setLibVars] = createSignal([]);
  const [libLoading, setLibLoading] = createSignal(false);
  const [importSelected, setImportSelected] = createSignal(new Set());
  const [importDomain, setImportDomain] = createSignal('');
  const [importing, setImporting] = createSignal(false);

  const [bulkOpen, setBulkOpen] = createSignal(false);

  let lastProjectId = null;
  let loadSeq = 0;

  const domains = createMemo(() => {
    const raw = props.domains;
    if (!Array.isArray(raw)) return [];
    return raw.map((d) => (d && d.domain ? d.domain : d)).filter((d) => d && d.id != null);
  });

  const domainMap = createMemo(() => {
    const m = new Map();
    for (const d of domains()) m.set(d.id, d.name);
    return m;
  });

  async function load(projectId) {
    if (projectId == null) return;
    const seq = ++loadSeq;
    setLoading(true);
    try {
      const res = await variablesApi.list(projectId);
      if (seq !== loadSeq) return;
      setRows(Array.isArray(res) ? res : []);
    } catch (err) {
      if (seq !== loadSeq) return;
      toast.error(err?.message || 'Failed to load variables');
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  createEffect(() => {
    const pid = props.projectId;
    live.generation();
    if (pid !== lastProjectId) {
      lastProjectId = pid;
      setRows([]);
      setFilter('all');
      setSearch('');
      setAdding(false);
      setDraft(emptyDraft());
      setEditing(null);
      setOverwriteConfirm(null);
      setDeleteTarget(null);
      setImportOpen(false);
      setBulkOpen(false);
    }
    if (pid != null) {
      load(pid);
    }
  });

  // Reset filter if the currently selected domain was deleted.
  createEffect(() => {
    const f = filter();
    if (f !== 'all' && f !== 'global') {
      const exists = domains().some((d) => String(d.id) === f);
      if (!exists) setFilter('all');
    }
  });

  const filteredRows = createMemo(() => {
    const f = filter();
    const q = search().trim().toLowerCase();
    const dMap = domainMap();
    return rows().filter((row) => {
      const v = row.variable;
      if (f === 'global' && v.ad_domain_id != null) return false;
      if (f !== 'all' && f !== 'global' && String(v.ad_domain_id) !== f) return false;
      if (!q) return true;
      const val = valueText(v.value).toLowerCase();
      const dName = (row.domain_name || dMap.get(v.ad_domain_id) || '').toLowerCase();
      const hName = (row.host_label || '').toLowerCase();
      return (
        String(v.key || '').toLowerCase().includes(q) ||
        val.includes(q) ||
        String(v.var_type || '').toLowerCase().includes(q) ||
        dName.includes(q) ||
        hName.includes(q)
      );
    });
  });

  const addCollision = createMemo(() => {
    const key = draft().key.trim();
    if (!key) return null;
    const domId = draft().ad_domain_id === '' ? null : Number(draft().ad_domain_id);
    return (
      rows().find(
        (r) =>
          r.variable.key === key &&
          r.variable.host_id == null &&
          (r.variable.ad_domain_id ?? null) === domId
      ) || null
    );
  });

  const bulkRows = createMemo(() => {
    const dMap = domainMap();
    return rows().map((row) => {
      const badge = scopeBadge(row, dMap);
      return {
        id: row.variable.id,
        label: row.variable.key,
        subtitle: badge.label,
      };
    });
  });

  async function doUpsert(payload, successMsg, after) {
    await variablesApi.upsert(props.projectId, payload);
    toast.info(successMsg);
    if (after) await after();
    await load(props.projectId);
  }

  async function handleAddSave() {
    if (savingAdd()) return;
    const key = draft().key.trim();
    if (!key) {
      toast.error('Variable key is required');
      return;
    }
    const parsed = parseValueForType(draft().var_type, draft().value);
    if (!parsed.ok) {
      toast.error(parsed.error);
      return;
    }
    const adDomainId = draft().ad_domain_id === '' ? null : Number(draft().ad_domain_id);
    const payload = {
      key,
      value: parsed.value,
      var_type: draft().var_type,
      host_id: null,
      ad_domain_id: adDomainId,
    };

    const existing = addCollision();
    if (existing) {
      const currentVal = valueText(existing.variable.value);
      setOverwriteConfirm({
        title: 'Overwrite Variable',
        message: `Variable "${key}" already exists in this scope.\n\nCurrent value:\n${currentVal}\n\nOverwrite it?`,
        onProceed: async () => {
          setSavingAdd(true);
          try {
            await doUpsert(payload, 'Variable saved', () => {
              setAdding(false);
              setDraft(emptyDraft());
            });
          } catch (err) {
            toast.error(err?.message || 'Failed to save variable');
          } finally {
            setSavingAdd(false);
          }
        },
      });
      return;
    }

    setSavingAdd(true);
    try {
      await doUpsert(payload, 'Variable saved', () => {
        setAdding(false);
        setDraft(emptyDraft());
      });
    } catch (err) {
      toast.error(err?.message || 'Failed to save variable');
    } finally {
      setSavingAdd(false);
    }
  }

  function startEdit(row) {
    const v = row.variable;
    const text = valueText(v.value);
    setEditing({
      id: v.id,
      key: v.key,
      originalKey: v.key,
      text,
      baseline: text,
      originalValue: v.value,
      var_type: VAR_TYPES.includes(v.var_type) ? v.var_type : 'string',
      host_id: v.host_id ?? null,
      ad_domain_id: v.ad_domain_id ?? null,
    });
  }

  function editCollisionOf(ed) {
    const key = ed.key.trim();
    if (!key || key === ed.originalKey) return null;
    return (
      rows().find(
        (r) =>
          r.variable.id !== ed.id &&
          r.variable.key === key &&
          (r.variable.host_id ?? null) === ed.host_id &&
          (r.variable.ad_domain_id ?? null) === ed.ad_domain_id
      ) || null
    );
  }

  async function commitEdit(ed, parsedValue) {
    setSavingEdit(true);
    try {
      const key = ed.key.trim();
      const renamed = key !== ed.originalKey;
      const res = await variablesApi.upsert(props.projectId, {
        key,
        value: parsedValue,
        var_type: ed.var_type,
        host_id: ed.host_id,
        ad_domain_id: ed.ad_domain_id,
      });
      if (renamed && res?.id !== ed.id) {
        await variablesApi.delete(ed.id);
      }
      toast.info('Variable updated');
      setEditing(null);
      await load(props.projectId);
    } catch (err) {
      toast.error(err?.message || 'Failed to update variable');
    } finally {
      setSavingEdit(false);
    }
  }

  async function handleEditSave() {
    const ed = editing();
    if (!ed || savingEdit()) return;
    const key = ed.key.trim();
    if (!key) {
      toast.error('Variable key is required');
      return;
    }
    const parsed = parseValueForType(ed.var_type, ed.text, ed.originalValue, ed.baseline);
    if (!parsed.ok) {
      toast.error(parsed.error);
      return;
    }

    // Re-read fresh values to detect concurrent changes and key collisions before overwriting.
    let freshRows = rows();
    try {
      const res = await variablesApi.list(props.projectId);
      if (Array.isArray(res)) freshRows = res;
    } catch (err) {
      toast.error(err?.message || 'Failed to check current variable state');
      return;
    }

    const freshSelf = freshRows.find((r) => r.variable.id === ed.id);
    if (!freshSelf) {
      toast.error('Variable no longer exists');
      setEditing(null);
      setRows(freshRows);
      return;
    }

    const colliding =
      key !== ed.originalKey
        ? freshRows.find(
            (r) =>
              r.variable.id !== ed.id &&
              r.variable.key === key &&
              (r.variable.host_id ?? null) === ed.host_id &&
              (r.variable.ad_domain_id ?? null) === ed.ad_domain_id
          )
        : null;

    if (colliding) {
      const currentVal = valueText(colliding.variable.value);
      setOverwriteConfirm({
        title: 'Key Collision — Overwrite Variable',
        message: `Another variable named "${key}" already exists in this scope.\n\nCurrent value:\n${currentVal}\n\nOverwrite it with your edit?`,
        onProceed: () => commitEdit(ed, parsed.value),
      });
      return;
    }

    const serverText = valueText(freshSelf.variable.value);
    if (serverText !== ed.baseline) {
      setOverwriteConfirm({
        title: 'Variable Changed — Overwrite?',
        message: `This variable changed since you opened it.\n\nCurrent value:\n${serverText}\n\nOverwrite with yours?`,
        onProceed: () => commitEdit(ed, parsed.value),
      });
      return;
    }

    await commitEdit(ed, parsed.value);
  }

  async function handleConfirmOverwrite() {
    const req = overwriteConfirm();
    setOverwriteConfirm(null);
    if (req && typeof req.onProceed === 'function') {
      await req.onProceed();
    }
  }

  async function handleConfirmDelete() {
    const target = deleteTarget();
    setDeleteTarget(null);
    if (!target) return;
    try {
      await variablesApi.delete(target.id);
      toast.info('Variable deleted');
      if (editing()?.id === target.id) setEditing(null);
      await load(props.projectId);
    } catch (err) {
      toast.error(err?.message || 'Failed to delete variable');
    }
  }

  async function handleCopy(text) {
    try {
      await copyText(text);
      toast.info('Copied to clipboard');
    } catch {
      toast.error('Failed to copy to clipboard');
    }
  }

  async function openImportModal() {
    setImportSelected(new Set());
    setImportDomain('');
    setImportOpen(true);
    setLibLoading(true);
    try {
      const list = await libraryApi.listVariables();
      setLibVars(Array.isArray(list) ? list : []);
    } catch (err) {
      toast.error(err?.message || 'Failed to load library variables');
      setLibVars([]);
    } finally {
      setLibLoading(false);
    }
  }

  const allLibSelected = createMemo(
    () => libVars().length > 0 && importSelected().size === libVars().length
  );

  function toggleLibAll() {
    if (allLibSelected()) {
      setImportSelected(new Set());
    } else {
      setImportSelected(new Set(libVars().map((v) => v.id)));
    }
  }

  function toggleLibOne(id) {
    setImportSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  async function handleImportLibrary() {
    const ids = Array.from(importSelected());
    if (ids.length === 0 || importing()) return;
    setImporting(true);
    try {
      const adDomainId = importDomain() === '' ? undefined : Number(importDomain());
      const res = await variablesApi.importLibrary(props.projectId, ids, adDomainId);
      const count = res?.imported ?? ids.length;
      toast.info(`Imported ${count} variable${count === 1 ? '' : 's'}`);
      setImportOpen(false);
      await load(props.projectId);
    } catch (err) {
      toast.error(err?.message || 'Failed to import variables');
    } finally {
      setImporting(false);
    }
  }

  async function handleBulkDelete(parentIds) {
    const res = await variablesApi.bulkDelete(parentIds);
    await load(props.projectId);
    return res;
  }

  function chipClass(active) {
    return active
      ? 'btn btn-primary btn-sm'
      : 'btn btn-sm';
  }

  return (
    <div class="flex flex-col gap-3">
      {/* Header & Toolbar */}
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <div class="flex items-center gap-2">
            <h2 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
              Project Variables
            </h2>
            <Show when={loading()}>
              <Loader2 class="h-3.5 w-3.5 animate-spin" style={{ color: 'var(--text-muted)' }} />
            </Show>
          </div>
          <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
            Define variables scoped to this project
            {domains().length > 0 ? ' or specific AD domains.' : '.'}
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            disabled={rows().length === 0}
            onClick={() => setBulkOpen(true)}
          >
            <Trash2 class="h-3.5 w-3.5" />
            <span>Delete...</span>
          </button>
          <button type="button" class="btn btn-sm" onClick={openImportModal}>
            <Download class="h-3.5 w-3.5" />
            <span>Import from Library</span>
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            onClick={() => {
              const defaultDomain =
                filter() !== 'all' && filter() !== 'global' ? filter() : '';
              setDraft({ ...emptyDraft(), ad_domain_id: defaultDomain });
              setAdding(true);
            }}
          >
            <Plus class="h-3.5 w-3.5" />
            <span>Add Variable</span>
          </button>
        </div>
      </div>

      {/* Filter chips & Search */}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class={chipClass(filter() === 'all')}
            onClick={() => setFilter('all')}
          >
            All
          </button>
          <button
            type="button"
            class={chipClass(filter() === 'global')}
            onClick={() => setFilter('global')}
          >
            Global
          </button>
          <For each={domains()}>
            {(d) => (
              <button
                type="button"
                class={chipClass(filter() === String(d.id))}
                onClick={() => setFilter(String(d.id))}
              >
                {d.name}
              </button>
            )}
          </For>
        </div>

        <div class="relative w-64 max-w-full">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2"
            style={{ color: 'var(--text-muted)' }}
          />
          <input
            type="text"
            class="input pl-8 text-xs"
            placeholder="Search key, value, scope..."
            value={search()}
            onInput={(e) => setSearch(e.currentTarget.value)}
          />
        </div>
      </div>

      {/* Inline Add Variable form */}
      <Show when={adding()}>
        <div class="card flex flex-col gap-2 p-3" style={{ 'background-color': 'var(--surface)' }}>
          <div class="grid grid-cols-1 gap-2 md:grid-cols-[180px_140px_110px_1fr]">
            <input
              type="text"
              class="input font-mono text-xs"
              placeholder="Variable key"
              value={draft().key}
              onInput={(e) => setDraft((p) => ({ ...p, key: e.currentTarget.value }))}
            />
            <Show when={domains().length > 0}>
              <select
                class="input text-xs"
                value={draft().ad_domain_id}
                onChange={(e) => setDraft((p) => ({ ...p, ad_domain_id: e.currentTarget.value }))}
              >
                <option value="">Global</option>
                <For each={domains()}>
                  {(d) => <option value={String(d.id)}>{d.name}</option>}
                </For>
              </select>
            </Show>
            <Show when={domains().length === 0}>
              <div
                class="flex items-center rounded border px-2 text-xs"
                style={{
                  'border-color': 'var(--border)',
                  'background-color': 'var(--surface-2)',
                  color: 'var(--text-muted)',
                }}
              >
                Global
              </div>
            </Show>
            <select
              class="input text-xs"
              value={draft().var_type}
              onChange={(e) => setDraft((p) => ({ ...p, var_type: e.currentTarget.value }))}
            >
              <For each={VAR_TYPES}>
                {(t) => <option value={t}>{t}</option>}
              </For>
            </select>
            <textarea
              class="input font-mono text-xs"
              rows={2}
              placeholder={
                draft().var_type === 'json'
                  ? '{"key": "value"}'
                  : draft().var_type === 'list'
                    ? 'One item per line or JSON array'
                    : 'Value'
              }
              value={draft().value}
              onInput={(e) => setDraft((p) => ({ ...p, value: e.currentTarget.value }))}
            />
          </div>

          <Show when={addCollision()}>
            <div class="text-xs" style={{ color: 'var(--warning)' }}>
              A variable named <span class="font-mono font-semibold">{draft().key.trim()}</span> already exists in this scope — saving will overwrite it.
            </div>
          </Show>

          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={!draft().key.trim() || savingAdd()}
              onClick={handleAddSave}
            >
              <Show when={savingAdd()}>
                <Loader2 class="h-3.5 w-3.5 animate-spin" />
              </Show>
              <span>Save</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              disabled={savingAdd()}
              onClick={() => {
                setAdding(false);
                setDraft(emptyDraft());
              }}
            >
              Cancel
            </button>
          </div>
        </div>
      </Show>

      {/* Variables Table */}
      <Show
        when={filteredRows().length > 0}
        fallback={
          <Show when={!adding() && !loading()}>
            <div
              class="card py-8 text-center text-xs"
              style={{ color: 'var(--text-muted)', 'background-color': 'var(--surface)' }}
            >
              {rows().length === 0
                ? 'No variables defined. Add one or import from library.'
                : 'No variables match the current filter.'}
            </div>
          </Show>
        }
      >
        <div class="card overflow-x-auto" style={{ 'background-color': 'var(--surface)' }}>
          <table class="w-full border-collapse text-left text-xs">
            <thead>
              <tr
                class="border-b"
                style={{
                  'border-color': 'var(--border)',
                  'background-color': 'var(--surface-2)',
                  color: 'var(--text-muted)',
                }}
              >
                <th class="px-3 py-2 font-semibold">Key</th>
                <th class="px-3 py-2 font-semibold">Value</th>
                <th class="w-24 px-3 py-2 font-semibold">Type</th>
                <th class="w-40 px-3 py-2 font-semibold">Scope</th>
                <th class="w-44 px-3 py-2 text-right font-semibold">Actions</th>
              </tr>
            </thead>
            <tbody>
              <For each={filteredRows()}>
                {(row) => {
                  const v = () => row.variable;
                  const isEditing = () => editing()?.id === v().id;
                  const badge = () => scopeBadge(row, domainMap());
                  const displayText = () => valueText(v().value);
                  const monoValue = () =>
                    v().var_type === 'file' || v().var_type === 'json' || v().var_type === 'list';
                  const collidingEdit = () => (isEditing() ? editCollisionOf(editing()) : null);

                  return (
                    <tr
                      class="border-b align-top last:border-b-0"
                      style={{ 'border-color': 'var(--border)' }}
                    >
                      {/* Key */}
                      <td class="px-3 py-2">
                        <Show
                          when={isEditing()}
                          fallback={
                            <span
                              class="break-all font-mono font-medium"
                              style={{ color: 'var(--accent)' }}
                            >
                              {v().key}
                            </span>
                          }
                        >
                          <div class="flex flex-col gap-1">
                            <input
                              type="text"
                              class="input font-mono text-xs"
                              value={editing().key}
                              onInput={(e) => {
                                const val = e.currentTarget.value;
                                setEditing((prev) => (prev ? { ...prev, key: val } : prev));
                              }}
                            />
                            <Show when={collidingEdit()}>
                              <span class="text-[11px]" style={{ color: 'var(--warning)' }}>
                                Collides with existing key in this scope
                              </span>
                            </Show>
                          </div>
                        </Show>
                      </td>

                      {/* Value */}
                      <td class="max-w-md px-3 py-2">
                        <Show
                          when={isEditing()}
                          fallback={
                            <pre
                              class={`m-0 max-h-24 overflow-y-auto whitespace-pre-wrap break-words ${
                                monoValue() ? 'font-mono text-[11px]' : 'font-sans text-xs'
                              }`}
                              style={{ color: 'var(--text)' }}
                            >
                              {displayText()}
                            </pre>
                          }
                        >
                          <textarea
                            class="input font-mono text-xs"
                            rows={4}
                            value={editing().text}
                            onInput={(e) => {
                              const val = e.currentTarget.value;
                              setEditing((prev) => (prev ? { ...prev, text: val } : prev));
                            }}
                          />
                        </Show>
                      </td>

                      {/* Type */}
                      <td class="px-3 py-2">
                        <Show
                          when={isEditing()}
                          fallback={
                            <span
                              class="inline-block rounded px-1.5 py-0.5 font-mono text-[11px]"
                              style={typeBadgeStyle(v().var_type)}
                            >
                              {v().var_type}
                            </span>
                          }
                        >
                          <select
                            class="input text-xs"
                            value={editing().var_type}
                            onChange={(e) => {
                              const val = e.currentTarget.value;
                              setEditing((prev) => (prev ? { ...prev, var_type: val } : prev));
                            }}
                          >
                            <For each={VAR_TYPES}>
                              {(t) => <option value={t}>{t}</option>}
                            </For>
                          </select>
                        </Show>
                      </td>

                      {/* Scope */}
                      <td class="px-3 py-2">
                        <span
                          class="inline-block max-w-full truncate rounded px-1.5 py-0.5 text-[11px]"
                          style={badge().style}
                          title={badge().label}
                        >
                          {badge().label}
                        </span>
                      </td>

                      {/* Actions */}
                      <td class="px-3 py-2 text-right">
                        <div class="inline-flex flex-wrap items-center justify-end gap-1">
                          <Show
                            when={isEditing()}
                            fallback={
                              <>
                                <button
                                  type="button"
                                  class="btn btn-sm"
                                  title="Copy full value"
                                  onClick={() => handleCopy(displayText())}
                                >
                                  <Copy class="h-3 w-3" />
                                  <span>Copy</span>
                                </button>
                                <button
                                  type="button"
                                  class="btn btn-sm"
                                  title="Edit variable"
                                  onClick={() => startEdit(row)}
                                >
                                  <Pencil class="h-3 w-3" />
                                  <span>Edit</span>
                                </button>
                                <button
                                  type="button"
                                  class="btn btn-sm"
                                  title="Delete variable"
                                  style={{ color: 'var(--danger)' }}
                                  onClick={() => setDeleteTarget({ id: v().id, key: v().key })}
                                >
                                  <Trash2 class="h-3 w-3" />
                                </button>
                              </>
                            }
                          >
                            <button
                              type="button"
                              class="btn btn-primary btn-sm"
                              disabled={savingEdit()}
                              onClick={handleEditSave}
                            >
                              <Show when={savingEdit()}>
                                <Loader2 class="h-3 w-3 animate-spin" />
                              </Show>
                              <span>Save</span>
                            </button>
                            <button
                              type="button"
                              class="btn btn-sm"
                              disabled={savingEdit()}
                              onClick={() => setEditing(null)}
                            >
                              Cancel
                            </button>
                          </Show>
                        </div>
                      </td>
                    </tr>
                  );
                }}
              </For>
            </tbody>
          </table>
        </div>
      </Show>

      {/* Import from Library Modal */}
      <Modal
        open={importOpen()}
        onClose={() => {
          if (!importing()) setImportOpen(false);
        }}
        title="Import Variables from Library"
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={importing()}
              onClick={() => setImportOpen(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={importing() || importSelected().size === 0}
              onClick={handleImportLibrary}
            >
              <Show when={importing()}>
                <Loader2 class="h-3.5 w-3.5 animate-spin" />
              </Show>
              <span>Import Selected ({importSelected().size})</span>
            </button>
          </>
        }
      >
        <div class="flex flex-col gap-3">
          <Show when={domains().length > 0}>
            <label class="flex flex-col gap-1 text-xs">
              <span style={{ color: 'var(--text-muted)' }}>Import into domain (optional)</span>
              <select
                class="input"
                value={importDomain()}
                onChange={(e) => setImportDomain(e.currentTarget.value)}
              >
                <option value="">Global</option>
                <For each={domains()}>
                  {(d) => <option value={String(d.id)}>{d.name}</option>}
                </For>
              </select>
            </label>
          </Show>

          <Show
            when={!libLoading()}
            fallback={
              <div class="flex items-center justify-center gap-2 py-8 text-xs" style={{ color: 'var(--text-muted)' }}>
                <Loader2 class="h-4 w-4 animate-spin" />
                <span>Loading library variables...</span>
              </div>
            }
          >
            <Show
              when={libVars().length > 0}
              fallback={
                <div class="py-6 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                  No variables found in Library. Create some in Library -&gt; Variables first.
                </div>
              }
            >
              <div
                class="flex items-center justify-between border-b pb-2 text-xs"
                style={{ 'border-color': 'var(--border)' }}
              >
                <button
                  type="button"
                  class="font-medium hover:underline"
                  style={{ color: 'var(--accent)' }}
                  onClick={toggleLibAll}
                >
                  {allLibSelected() ? 'Deselect All' : 'Select All'}
                </button>
                <span class="tabular-nums" style={{ color: 'var(--text-muted)' }}>
                  {importSelected().size} selected
                </span>
              </div>
              <div class="flex max-h-80 flex-col gap-1 overflow-y-auto">
                <For each={libVars()}>
                  {(lv) => (
                    <label class="flex cursor-pointer items-start gap-2 rounded px-2 py-1.5 hover:bg-[var(--surface-2)]">
                      <input
                        type="checkbox"
                        class="mt-0.5"
                        checked={importSelected().has(lv.id)}
                        onChange={() => toggleLibOne(lv.id)}
                      />
                      <div class="min-w-0 flex-1">
                        <div class="flex items-center gap-2">
                          <span class="font-mono text-xs font-semibold" style={{ color: 'var(--accent)' }}>
                            {lv.key}
                          </span>
                          <span
                            class="rounded px-1.5 py-0.5 font-mono text-[10px]"
                            style={typeBadgeStyle(lv.var_type)}
                          >
                            {lv.var_type}
                          </span>
                        </div>
                        <div class="truncate text-[11px]" style={{ color: 'var(--text-muted)' }}>
                          {lv.description || valueText(lv.value)}
                        </div>
                      </div>
                    </label>
                  )}
                </For>
              </div>
            </Show>
          </Show>
        </div>
      </Modal>

      {/* Bulk Delete Modal */}
      <BulkDeleteModal
        open={bulkOpen()}
        title="Delete Variables"
        rows={bulkRows()}
        onDelete={handleBulkDelete}
        onClose={() => setBulkOpen(false)}
      />

      {/* Single Delete Confirm */}
      <Confirm
        open={deleteTarget() !== null}
        title="Delete Variable"
        message={
          deleteTarget()
            ? `Are you sure you want to delete the variable "${deleteTarget().key}"?`
            : ''
        }
        confirmLabel="Delete"
        danger
        onConfirm={handleConfirmDelete}
        onCancel={() => setDeleteTarget(null)}
      />

      {/* Overwrite / Collision Confirm */}
      <Confirm
        open={overwriteConfirm() !== null}
        title={overwriteConfirm()?.title || 'Overwrite Variable'}
        message={
          <span class="whitespace-pre-wrap break-words font-mono text-xs">
            {overwriteConfirm()?.message || ''}
          </span>
        }
        confirmLabel="Overwrite"
        danger
        onConfirm={handleConfirmOverwrite}
        onCancel={() => setOverwriteConfirm(null)}
      />
    </div>
  );
}

export default VariablesPanel;
