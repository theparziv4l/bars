import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import {
  CheckSquare,
  Download,
  ExternalLink,
  GitBranch,
  Plus,
  Trash2,
  Upload,
  Variable,
  X,
} from 'lucide-solid';
import { checklistsApi, flowsApi, libraryApi } from '../lib/api.js';
import { navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import { useLive } from '../lib/ws.js';
import BulkDeleteModal from '../components/BulkDeleteModal.jsx';
import Confirm from '../components/Confirm.jsx';
import Modal from '../components/Modal.jsx';

function valueText(v) {
  if (typeof v === 'string') return v;
  if (v === null || v === undefined) return '';
  return JSON.stringify(v);
}

function todayUtc() {
  return new Date().toISOString().slice(0, 10);
}

function emptyVarForm() {
  return { key: '', value: '', var_type: 'string', description: '' };
}

function varFormFrom(v) {
  return {
    key: v.key || '',
    value: valueText(v.value),
    var_type: v.var_type || 'string',
    description: v.description || '',
  };
}

function collectWarnings(res) {
  const out = [];
  if (Array.isArray(res?.warnings)) {
    for (const w of res.warnings) out.push(String(w));
  }
  const skipped = res?.skipped_steps;
  if (Array.isArray(skipped)) {
    for (const s of skipped) {
      out.push(typeof s === 'string' ? s : JSON.stringify(s));
    }
  } else if (typeof skipped === 'number' && skipped > 0) {
    out.push(`${skipped} step(s) skipped during import`);
  }
  return out;
}

const SPEED_STYLES = {
  stealth: {
    label: 'Stealth',
    style: {
      color: 'var(--accent)',
      'background-color': 'color-mix(in srgb, var(--accent) 14%, transparent)',
      border: '1px solid color-mix(in srgb, var(--accent) 30%, transparent)',
    },
  },
  fast: {
    label: 'Fast',
    style: {
      color: 'var(--orange)',
      'background-color': 'color-mix(in srgb, var(--orange) 14%, transparent)',
      border: '1px solid color-mix(in srgb, var(--orange) 30%, transparent)',
    },
  },
  default: {
    label: 'Default',
    style: {
      color: 'var(--success)',
      'background-color': 'color-mix(in srgb, var(--success) 14%, transparent)',
      border: '1px solid color-mix(in srgb, var(--success) 30%, transparent)',
    },
  },
};

function SpeedBadge(props) {
  const meta = () => SPEED_STYLES[props.profile] || SPEED_STYLES.default;
  return (
    <span
      class="inline-flex items-center rounded px-1.5 py-0.5 text-[11px] font-medium"
      style={meta().style}
    >
      {meta().label}
    </span>
  );
}

export default function LibraryScreen() {
  const live = useLive();

  const [tab, setTab] = createSignal('checklists');
  const [groups, setGroups] = createSignal([]);
  const [flows, setFlows] = createSignal([]);
  const [vars, setVars] = createSignal([]);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal(false);
  const [warnings, setWarnings] = createSignal([]);

  // Create template/flow prompt modal
  const [createKind, setCreateKind] = createSignal(null); // 'group' | 'flow' | null
  const [createName, setCreateName] = createSignal('');
  let createInputRef;

  // Delete confirmation modal
  const [deleteTarget, setDeleteTarget] = createSignal(null); // { kind: 'group'|'flow'|'var', id, name }

  // Bulk delete modal
  const [bulkOpen, setBulkOpen] = createSignal(false);

  // Inline variable add / edit
  const [newVar, setNewVar] = createSignal(null);
  const [editVar, setEditVar] = createSignal(null); // { id, form }

  // Hidden file input for JSON imports
  let fileInputRef;
  let pendingImportKind = null;

  let loadSeq = 0;

  async function loadAll() {
    const seq = ++loadSeq;
    try {
      const [gList, fList, vList] = await Promise.all([
        checklistsApi.listGroups(null),
        flowsApi.list(null),
        libraryApi.listVariables(),
      ]);
      if (seq !== loadSeq) return;
      const visibleGroups = (Array.isArray(gList) ? gList : []).filter(
        (row) => row?.group && !row.group.is_trashed
      );
      setGroups(visibleGroups);
      setFlows(Array.isArray(fList) ? fList : []);
      setVars(Array.isArray(vList) ? vList : []);
    } catch (err) {
      if (seq !== loadSeq) return;
      toast.error(err?.message || 'Failed to load library');
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  createEffect(() => {
    live.generation();
    loadAll();
  });

  createEffect(() => {
    if (createKind() && createInputRef) {
      queueMicrotask(() => createInputRef && createInputRef.focus());
    }
  });

  // ------------------------------------------------------------------ import / export

  function triggerImport(kind) {
    if (busy()) return;
    pendingImportKind = kind;
    if (fileInputRef) {
      fileInputRef.value = '';
      fileInputRef.click();
    }
  }

  async function handleFileSelected(e) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = '';
    const kind = pendingImportKind;
    pendingImportKind = null;
    if (!file || !kind) return;

    let doc;
    try {
      const text = await file.text();
      doc = JSON.parse(text);
    } catch (err) {
      toast.error(`Invalid JSON content: ${err?.message || err}`);
      return;
    }

    setBusy(true);
    try {
      if (kind === 'library') {
        const res = await libraryApi.importWhole(doc);
        const w = collectWarnings(res);
        setWarnings(w);
        const g = res?.groups ?? 0;
        const f = res?.flows ?? 0;
        const v = res?.variables ?? 0;
        toast.info(
          w.length > 0
            ? `Imported ${g} checklists, ${f} flows, ${v} variables (${w.length} warning(s))`
            : `Imported ${g} checklists, ${f} flows, ${v} variables`
        );
      } else if (kind === 'checklists') {
        const res = await checklistsApi.importChecklists({}, doc);
        const count = Array.isArray(res?.created_ids) ? res.created_ids.length : 0;
        setWarnings([]);
        toast.info(`Imported ${count} templates`);
      } else if (kind === 'flows') {
        const res = await flowsApi.importFlows({}, doc);
        const w = collectWarnings(res);
        setWarnings(w);
        const count = res?.count ?? 0;
        toast.info(
          w.length > 0
            ? `Imported ${count} templates (${w.length} warning(s))`
            : `Imported ${count} templates`
        );
      } else if (kind === 'variables') {
        const res = await libraryApi.importVariables(doc);
        setWarnings([]);
        toast.info(`Imported ${res?.imported ?? 0} variables`);
      }
      await loadAll();
    } catch (err) {
      toast.error(err?.message || 'Import failed');
    } finally {
      setBusy(false);
    }
  }

  async function runExport(fn, label) {
    if (busy()) return;
    setBusy(true);
    try {
      const filename = await fn();
      toast.info(`${label} exported as ${filename}`);
    } catch (err) {
      toast.error(err?.message || 'Export failed');
    } finally {
      setBusy(false);
    }
  }

  // ------------------------------------------------------------------ create / update / delete

  function openCreate(kind) {
    setCreateName('');
    setCreateKind(kind);
  }

  async function submitCreate(e) {
    if (e) e.preventDefault();
    const kind = createKind();
    const name = createName().trim();
    if (!kind || !name) return;

    setBusy(true);
    try {
      if (kind === 'group') {
        await checklistsApi.createGroup({
          name,
          description: 'Global template',
          is_template: true,
        });
        toast.info('Template created');
      } else {
        await flowsApi.create({
          name,
          description: 'Global flow template',
          is_template: true,
        });
        toast.info('Flow template created');
      }
      setCreateKind(null);
      await loadAll();
    } catch (err) {
      toast.error(err?.message || 'Create failed');
    } finally {
      setBusy(false);
    }
  }

  async function updateGroup(id, patch) {
    try {
      await checklistsApi.updateGroup(id, patch);
      setGroups((prev) =>
        prev.map((row) =>
          row.group.id === id ? { ...row, group: { ...row.group, ...patch } } : row
        )
      );
    } catch (err) {
      toast.error(err?.message || 'Failed to update template');
      loadAll();
    }
  }

  async function updateFlow(id, patch) {
    try {
      await flowsApi.update(id, patch);
      setFlows((prev) =>
        prev.map((row) =>
          row.flow.id === id ? { ...row, flow: { ...row.flow, ...patch } } : row
        )
      );
    } catch (err) {
      toast.error(err?.message || 'Failed to update flow template');
      loadAll();
    }
  }

  async function confirmDelete() {
    const target = deleteTarget();
    setDeleteTarget(null);
    if (!target) return;

    try {
      if (target.kind === 'group') {
        await checklistsApi.deleteGroup(target.id, true);
        toast.info('Template deleted');
      } else if (target.kind === 'flow') {
        await flowsApi.delete(target.id);
        toast.info('Flow template deleted');
      } else if (target.kind === 'var') {
        await libraryApi.deleteVariable(target.id);
        toast.info('Variable deleted');
      }
      await loadAll();
    } catch (err) {
      toast.error(err?.message || 'Delete failed');
    }
  }

  // ------------------------------------------------------------------ variables

  function startAddVar() {
    setNewVar(emptyVarForm());
  }

  function patchNewVar(patch) {
    setNewVar((prev) => (prev ? { ...prev, ...patch } : prev));
  }

  async function saveNewVar() {
    const f = newVar();
    if (!f) return;
    if (!f.key) {
      toast.error('Variable key is required');
      return;
    }
    try {
      await libraryApi.createVariable({
        key: f.key,
        value: f.value,
        var_type: f.var_type,
        description: f.description,
        is_default_import: false,
      });
      setNewVar(null);
      toast.info('Variable created');
      await loadAll();
    } catch (err) {
      toast.error(err?.message || 'Failed to create variable');
    }
  }

  function startEditVar(v) {
    setEditVar({ id: v.id, form: varFormFrom(v) });
  }

  function patchEditVar(patch) {
    setEditVar((prev) => (prev ? { ...prev, form: { ...prev.form, ...patch } } : prev));
  }

  async function saveEditVar(orig) {
    const cur = editVar();
    if (!cur || cur.id !== orig.id) return;
    const f = cur.form;
    if (!f.key) {
      toast.error('Variable key is required');
      return;
    }
    // Preserve original JSON value (object/array/number/null) when text is unchanged.
    const nextValue = f.value === valueText(orig.value) ? orig.value : f.value;
    try {
      await libraryApi.updateVariable(orig.id, {
        key: f.key,
        value: nextValue,
        var_type: f.var_type,
        description: f.description,
      });
      setEditVar(null);
      toast.info('Variable updated');
      await loadAll();
    } catch (err) {
      toast.error(err?.message || 'Failed to update variable');
    }
  }

  async function toggleVarDefault(v, checked) {
    try {
      await libraryApi.updateVariable(v.id, { is_default_import: checked });
      setVars((prev) =>
        prev.map((item) => (item.id === v.id ? { ...item, is_default_import: checked } : item))
      );
    } catch (err) {
      toast.error(err?.message || 'Failed to update variable');
      loadAll();
    }
  }

  // ------------------------------------------------------------------ bulk delete

  const bulkConfig = createMemo(() => {
    const active = tab();
    if (active === 'checklists') {
      return {
        title: 'Delete Library Checklists',
        rows: groups().map((row) => ({
          id: row.group.id,
          label: row.group.name,
          subtitle: `${row.items?.length ?? row.stats?.total ?? 0} items`,
        })),
        onDelete: (ids) => checklistsApi.bulkDeleteGroups(ids, true),
      };
    }
    if (active === 'flows') {
      return {
        title: 'Delete Library Flows',
        rows: flows().map((row) => ({
          id: row.flow.id,
          label: row.flow.name,
          subtitle: `${row.step_count ?? 0} steps`,
        })),
        onDelete: (ids) => flowsApi.bulkDelete(ids),
      };
    }
    return {
      title: 'Delete Library Variables',
      rows: vars().map((v) => ({
        id: v.id,
        label: v.key,
        subtitle: v.var_type,
      })),
      onDelete: (ids) => libraryApi.bulkDeleteVariables(ids),
    };
  });

  const deleteMessage = () => {
    const t = deleteTarget();
    if (!t) return '';
    if (t.kind === 'group') return `Are you sure you want to delete template "${t.name}"?`;
    if (t.kind === 'flow') return `Are you sure you want to delete flow template "${t.name}"?`;
    return `Are you sure you want to delete variable "${t.name}"?`;
  };

  return (
    <div class="flex flex-col gap-4">
      {/* Hidden JSON file picker */}
      <input
        ref={(el) => (fileInputRef = el)}
        type="file"
        accept=".json,application/json"
        class="hidden"
        onChange={handleFileSelected}
      />

      {/* Header */}
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 class="text-xl font-semibold">Library</h1>
          <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
            Manage global templates for checklists, flows, and variables
          </p>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <Show when={busy()}>
            <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
              Working...
            </span>
          </Show>
          <button
            type="button"
            class="btn btn-sm"
            disabled={busy()}
            onClick={() => triggerImport('library')}
          >
            <Upload class="h-3.5 w-3.5" />
            Import Whole Library
          </button>
          <button
            type="button"
            class="btn btn-sm"
            disabled={busy()}
            onClick={() =>
              runExport(
                () => libraryApi.exportWhole(`full_library_export_${todayUtc()}.json`),
                'Library'
              )
            }
          >
            <Download class="h-3.5 w-3.5" />
            Export Whole Library
          </button>
        </div>
      </div>

      {/* Import warnings banner */}
      <Show when={warnings().length > 0}>
        <div
          class="card flex flex-col gap-1.5 p-3 text-xs"
          style={{ 'border-color': 'var(--warning)' }}
        >
          <div class="flex items-center justify-between gap-2">
            <span class="font-medium" style={{ color: 'var(--warning)' }}>
              Import warnings ({warnings().length})
            </span>
            <button
              type="button"
              class="btn btn-ghost btn-sm"
              onClick={() => setWarnings([])}
            >
              <X class="h-3.5 w-3.5" />
              Dismiss warnings
            </button>
          </div>
          <ul class="flex flex-col gap-0.5 pl-4 list-disc">
            <For each={warnings().slice(0, 50)}>
              {(w) => <li style={{ color: 'var(--warning)' }}>{w}</li>}
            </For>
          </ul>
          <Show when={warnings().length > 50}>
            <div style={{ color: 'var(--text-muted)' }}>
              ... and {warnings().length - 50} more warnings
            </div>
          </Show>
        </div>
      </Show>

      {/* Tabs */}
      <div
        class="flex items-center gap-1 border-b"
        style={{ 'border-color': 'var(--border)' }}
        role="tablist"
      >
        <button
          type="button"
          role="tab"
          aria-selected={tab() === 'checklists'}
          class="flex items-center gap-1.5 border-b-2 px-3 py-2 text-sm font-medium transition-colors"
          style={{
            'border-color': tab() === 'checklists' ? 'var(--accent)' : 'transparent',
            color: tab() === 'checklists' ? 'var(--text)' : 'var(--text-muted)',
          }}
          onClick={() => setTab('checklists')}
        >
          <CheckSquare class="h-3.5 w-3.5" />
          Checklists
          <span class="text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
            ({groups().length})
          </span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab() === 'flows'}
          class="flex items-center gap-1.5 border-b-2 px-3 py-2 text-sm font-medium transition-colors"
          style={{
            'border-color': tab() === 'flows' ? 'var(--accent)' : 'transparent',
            color: tab() === 'flows' ? 'var(--text)' : 'var(--text-muted)',
          }}
          onClick={() => setTab('flows')}
        >
          <GitBranch class="h-3.5 w-3.5" />
          Flows
          <span class="text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
            ({flows().length})
          </span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab() === 'variables'}
          class="flex items-center gap-1.5 border-b-2 px-3 py-2 text-sm font-medium transition-colors"
          style={{
            'border-color': tab() === 'variables' ? 'var(--accent)' : 'transparent',
            color: tab() === 'variables' ? 'var(--text)' : 'var(--text-muted)',
          }}
          onClick={() => setTab('variables')}
        >
          <Variable class="h-3.5 w-3.5" />
          Variables
          <span class="text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
            ({vars().length})
          </span>
        </button>
      </div>

      {/* Loading */}
      <Show when={!loading()} fallback={<div class="py-8 text-center text-sm" style={{ color: 'var(--text-muted)' }}>Loading...</div>}>
        {/* CHECKLISTS TAB */}
        <Show when={tab() === 'checklists'}>
          <div class="flex flex-col gap-3">
            <div class="flex flex-wrap items-center gap-2">
              <button type="button" class="btn btn-primary btn-sm" onClick={() => openCreate('group')}>
                <Plus class="h-3.5 w-3.5" />
                New Template
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() => triggerImport('checklists')}
              >
                <Upload class="h-3.5 w-3.5" />
                Import JSON
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() =>
                  runExport(
                    () => checklistsApi.exportChecklists({}, `checklists_export_${todayUtc()}.json`),
                    'Checklists'
                  )
                }
              >
                <Download class="h-3.5 w-3.5" />
                Export All
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={groups().length === 0}
                onClick={() => setBulkOpen(true)}
              >
                <Trash2 class="h-3.5 w-3.5" />
                Delete...
              </button>
            </div>

            <Show
              when={groups().length > 0}
              fallback={
                <div class="card py-10 text-center text-sm" style={{ color: 'var(--text-muted)' }}>
                  No checklist templates found. Create one to get started.
                </div>
              }
            >
              <div class="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
                <For each={groups()}>
                  {(row) => {
                    const g = () => row.group;
                    const itemCount = () => row.items?.length ?? row.stats?.total ?? 0;
                    return (
                      <div class="card flex flex-col gap-2.5 p-3.5">
                        <div class="flex items-start justify-between gap-2">
                          <button
                            type="button"
                            class="min-w-0 truncate text-left text-base font-semibold hover:underline"
                            style={{ color: 'var(--text)' }}
                            title={g().name}
                            onClick={() => navigate(`/library/group/${g().id}`)}
                          >
                            {g().name}
                          </button>
                          <SpeedBadge profile={g().speed_profile} />
                        </div>

                        <p class="line-clamp-2 text-xs" style={{ color: 'var(--text-muted)' }}>
                          {g().description || 'No description'}
                        </p>

                        <div class="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            class="btn btn-sm"
                            onClick={() => navigate(`/library/group/${g().id}`)}
                          >
                            <ExternalLink class="h-3 w-3" />
                            Open
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            disabled={busy()}
                            onClick={() =>
                              runExport(
                                () =>
                                  checklistsApi.exportChecklists(
                                    { group_id: g().id },
                                    `checklist_${g().id}_${todayUtc()}.json`
                                  ),
                                'Template'
                              )
                            }
                          >
                            <Download class="h-3 w-3" />
                            Export
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            onClick={() =>
                              setDeleteTarget({ kind: 'group', id: g().id, name: g().name })
                            }
                          >
                            <Trash2 class="h-3 w-3" />
                            Delete
                          </button>
                        </div>

                        <div
                          class="flex flex-wrap items-center justify-between gap-2 border-t pt-2 text-xs"
                          style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                        >
                          <div class="flex items-center gap-1.5 tabular-nums">
                            <span>{itemCount()} items</span>
                            <span>|</span>
                            <span>Global Template</span>
                          </div>
                        </div>

                        <div class="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-xs">
                          <label class="flex cursor-pointer items-center gap-1.5">
                            <input
                              type="checkbox"
                              checked={Boolean(g().is_default_import)}
                              onChange={(e) =>
                                updateGroup(g().id, { is_default_import: e.currentTarget.checked })
                              }
                            />
                            <span
                              style={{
                                color: g().is_default_import ? 'var(--accent)' : 'var(--text-muted)',
                              }}
                            >
                              Default import
                            </span>
                          </label>
                          <label class="flex cursor-pointer items-center gap-1.5">
                            <input
                              type="checkbox"
                              checked={Boolean(g().requires_auth)}
                              onChange={(e) =>
                                updateGroup(g().id, { requires_auth: e.currentTarget.checked })
                              }
                            />
                            <span
                              style={{
                                color: g().requires_auth ? 'var(--purple)' : 'var(--text-muted)',
                              }}
                            >
                              Domain based
                            </span>
                          </label>
                          <label class="flex items-center gap-1.5">
                            <span style={{ color: 'var(--text-muted)' }}>Speed</span>
                            <select
                              class="input py-0.5 text-xs"
                              style={{ width: 'auto' }}
                              aria-label="Speed profile"
                              value={g().speed_profile || 'default'}
                              onChange={(e) =>
                                updateGroup(g().id, { speed_profile: e.currentTarget.value })
                              }
                            >
                              <option value="stealth">stealth</option>
                              <option value="default">default</option>
                              <option value="fast">fast</option>
                            </select>
                          </label>
                        </div>
                      </div>
                    );
                  }}
                </For>
              </div>
            </Show>
          </div>
        </Show>

        {/* FLOWS TAB */}
        <Show when={tab() === 'flows'}>
          <div class="flex flex-col gap-3">
            <div class="flex flex-wrap items-center gap-2">
              <button type="button" class="btn btn-primary btn-sm" onClick={() => openCreate('flow')}>
                <Plus class="h-3.5 w-3.5" />
                New Flow
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() => triggerImport('flows')}
              >
                <Upload class="h-3.5 w-3.5" />
                Import JSON
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() =>
                  runExport(
                    () => flowsApi.exportFlows({}, `flow_library_export_${todayUtc()}.json`),
                    'Flows'
                  )
                }
              >
                <Download class="h-3.5 w-3.5" />
                Export All
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={flows().length === 0}
                onClick={() => setBulkOpen(true)}
              >
                <Trash2 class="h-3.5 w-3.5" />
                Delete...
              </button>
            </div>

            <Show
              when={flows().length > 0}
              fallback={
                <div class="card py-10 text-center text-sm" style={{ color: 'var(--text-muted)' }}>
                  No flow templates found. Create one to get started.
                </div>
              }
            >
              <div class="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
                <For each={flows()}>
                  {(row) => {
                    const f = () => row.flow;
                    return (
                      <div class="card flex flex-col gap-2.5 p-3.5">
                        <button
                          type="button"
                          class="min-w-0 truncate text-left text-base font-semibold hover:underline"
                          style={{ color: 'var(--text)' }}
                          title={f().name}
                          onClick={() => navigate(`/library/flow/${f().id}`)}
                        >
                          {f().name}
                        </button>

                        <p class="line-clamp-2 text-xs" style={{ color: 'var(--text-muted)' }}>
                          {f().description || 'No description'}
                        </p>

                        <div class="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            class="btn btn-sm"
                            onClick={() => navigate(`/library/flow/${f().id}`)}
                          >
                            <ExternalLink class="h-3 w-3" />
                            Open
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            disabled={busy()}
                            onClick={() =>
                              runExport(
                                () =>
                                  flowsApi.exportFlows(
                                    { flow_id: f().id },
                                    `flow_template_${f().id}_${todayUtc()}.json`
                                  ),
                                'Flow template'
                              )
                            }
                          >
                            <Download class="h-3 w-3" />
                            Export
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            onClick={() =>
                              setDeleteTarget({ kind: 'flow', id: f().id, name: f().name })
                            }
                          >
                            <Trash2 class="h-3 w-3" />
                            Delete
                          </button>
                        </div>

                        <div
                          class="flex flex-wrap items-center gap-1.5 border-t pt-2 text-xs tabular-nums"
                          style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                        >
                          <span>{row.step_count ?? 0} steps</span>
                          <span>|</span>
                          <span>Global Template</span>
                        </div>

                        <div class="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-xs">
                          <label class="flex cursor-pointer items-center gap-1.5">
                            <input
                              type="checkbox"
                              checked={Boolean(f().is_default_import)}
                              onChange={(e) =>
                                updateFlow(f().id, { is_default_import: e.currentTarget.checked })
                              }
                            />
                            <span
                              style={{
                                color: f().is_default_import ? 'var(--accent)' : 'var(--text-muted)',
                              }}
                            >
                              Default import
                            </span>
                          </label>
                          <label class="flex cursor-pointer items-center gap-1.5">
                            <input
                              type="checkbox"
                              checked={Boolean(f().requires_auth)}
                              onChange={(e) =>
                                updateFlow(f().id, { requires_auth: e.currentTarget.checked })
                              }
                            />
                            <span
                              style={{
                                color: f().requires_auth ? 'var(--purple)' : 'var(--text-muted)',
                              }}
                            >
                              Domain based
                            </span>
                          </label>
                        </div>
                      </div>
                    );
                  }}
                </For>
              </div>
            </Show>
          </div>
        </Show>

        {/* VARIABLES TAB */}
        <Show when={tab() === 'variables'}>
          <div class="flex flex-col gap-3">
            <div class="flex flex-wrap items-center gap-2">
              <button type="button" class="btn btn-primary btn-sm" onClick={startAddVar}>
                <Plus class="h-3.5 w-3.5" />
                Add Variable
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() => triggerImport('variables')}
              >
                <Upload class="h-3.5 w-3.5" />
                Import JSON
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={busy()}
                onClick={() =>
                  runExport(
                    () => libraryApi.exportVariables(`variables_library_export_${todayUtc()}.json`),
                    'Variables'
                  )
                }
              >
                <Download class="h-3.5 w-3.5" />
                Export
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={vars().length === 0}
                onClick={() => setBulkOpen(true)}
              >
                <Trash2 class="h-3.5 w-3.5" />
                Delete...
              </button>
            </div>

            <Show
              when={vars().length > 0 || newVar() !== null}
              fallback={
                <div class="card py-10 text-center text-sm" style={{ color: 'var(--text-muted)' }}>
                  No library variables defined. Add one to create a default variable template.
                </div>
              }
            >
              <div class="card overflow-x-auto">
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
                      <th class="px-3 py-2 font-semibold">Type</th>
                      <th class="px-3 py-2 font-semibold">Description</th>
                      <th class="px-3 py-2 font-semibold">Default import</th>
                      <th class="px-3 py-2 font-semibold text-right">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    <Show when={newVar()}>
                      {(f) => (
                        <tr
                          class="border-b align-top"
                          style={{
                            'border-color': 'var(--border)',
                            'background-color': 'var(--surface-2)',
                          }}
                        >
                          <td class="px-3 py-2">
                            <input
                              type="text"
                              class="input font-mono text-xs"
                              placeholder="Variable Key"
                              value={f().key}
                              onInput={(e) => patchNewVar({ key: e.currentTarget.value })}
                            />
                          </td>
                          <td class="px-3 py-2">
                            <textarea
                              rows="1"
                              class="input font-mono text-xs"
                              placeholder="Value"
                              value={f().value}
                              onInput={(e) => patchNewVar({ value: e.currentTarget.value })}
                            />
                          </td>
                          <td class="px-3 py-2">
                            <select
                              class="input text-xs"
                              value={f().var_type}
                              onChange={(e) => patchNewVar({ var_type: e.currentTarget.value })}
                            >
                              <option value="string">string</option>
                              <option value="file">file</option>
                            </select>
                          </td>
                          <td class="px-3 py-2">
                            <input
                              type="text"
                              class="input text-xs"
                              placeholder="Description"
                              value={f().description}
                              onInput={(e) => patchNewVar({ description: e.currentTarget.value })}
                            />
                          </td>
                          <td class="px-3 py-2" style={{ color: 'var(--text-muted)' }}>
                            -
                          </td>
                          <td class="px-3 py-2 text-right whitespace-nowrap">
                            <div class="inline-flex items-center gap-1.5">
                              <button type="button" class="btn btn-primary btn-sm" onClick={saveNewVar}>
                                Save
                              </button>
                              <button type="button" class="btn btn-sm" onClick={() => setNewVar(null)}>
                                Cancel
                              </button>
                            </div>
                          </td>
                        </tr>
                      )}
                    </Show>

                    <For each={vars()}>
                      {(v) => {
                        const isEditing = () => editVar()?.id === v.id;
                        const displayValue = () => valueText(v.value);
                        return (
                          <tr
                            class="border-b last:border-b-0 align-top"
                            style={{ 'border-color': 'var(--border)' }}
                          >
                            <Show
                              when={isEditing()}
                              fallback={
                                <>
                                  <td
                                    class="px-3 py-2 font-mono font-medium"
                                    style={{ color: 'var(--accent)' }}
                                  >
                                    {v.key}
                                  </td>
                                  <td
                                    class="max-w-[320px] truncate px-3 py-2 font-mono"
                                    title={displayValue()}
                                  >
                                    {displayValue()}
                                  </td>
                                  <td
                                    class="px-3 py-2"
                                    style={{
                                      color: v.var_type === 'file' ? 'var(--accent)' : 'var(--text-muted)',
                                    }}
                                  >
                                    {v.var_type}
                                  </td>
                                  <td class="px-3 py-2" style={{ color: 'var(--text-muted)' }}>
                                    {v.description || '-'}
                                  </td>
                                  <td class="px-3 py-2">
                                    <input
                                      type="checkbox"
                                      aria-label={`Default import for ${v.key}`}
                                      checked={Boolean(v.is_default_import)}
                                      onChange={(e) => toggleVarDefault(v, e.currentTarget.checked)}
                                    />
                                  </td>
                                  <td class="px-3 py-2 text-right whitespace-nowrap">
                                    <div class="inline-flex items-center gap-1.5">
                                      <button
                                        type="button"
                                        class="btn btn-sm"
                                        onClick={() => startEditVar(v)}
                                      >
                                        Edit
                                      </button>
                                      <button
                                        type="button"
                                        class="btn btn-sm"
                                        onClick={() =>
                                          setDeleteTarget({ kind: 'var', id: v.id, name: v.key })
                                        }
                                      >
                                        Delete
                                      </button>
                                    </div>
                                  </td>
                                </>
                              }
                            >
                              <td class="px-3 py-2">
                                <input
                                  type="text"
                                  class="input font-mono text-xs"
                                  value={editVar()?.form.key ?? ''}
                                  onInput={(e) => patchEditVar({ key: e.currentTarget.value })}
                                />
                              </td>
                              <td class="px-3 py-2">
                                <textarea
                                  rows="1"
                                  class="input font-mono text-xs"
                                  value={editVar()?.form.value ?? ''}
                                  onInput={(e) => patchEditVar({ value: e.currentTarget.value })}
                                />
                              </td>
                              <td class="px-3 py-2">
                                <select
                                  class="input text-xs"
                                  value={editVar()?.form.var_type ?? 'string'}
                                  onChange={(e) => patchEditVar({ var_type: e.currentTarget.value })}
                                >
                                  <option value="string">string</option>
                                  <option value="file">file</option>
                                </select>
                              </td>
                              <td class="px-3 py-2">
                                <input
                                  type="text"
                                  class="input text-xs"
                                  value={editVar()?.form.description ?? ''}
                                  onInput={(e) =>
                                    patchEditVar({ description: e.currentTarget.value })
                                  }
                                />
                              </td>
                              <td class="px-3 py-2">
                                <input
                                  type="checkbox"
                                  aria-label={`Default import for ${v.key}`}
                                  checked={Boolean(v.is_default_import)}
                                  onChange={(e) => toggleVarDefault(v, e.currentTarget.checked)}
                                />
                              </td>
                              <td class="px-3 py-2 text-right whitespace-nowrap">
                                <div class="inline-flex items-center gap-1.5">
                                  <button
                                    type="button"
                                    class="btn btn-primary btn-sm"
                                    onClick={() => saveEditVar(v)}
                                  >
                                    Save
                                  </button>
                                  <button
                                    type="button"
                                    class="btn btn-sm"
                                    onClick={() => setEditVar(null)}
                                  >
                                    Cancel
                                  </button>
                                </div>
                              </td>
                            </Show>
                          </tr>
                        );
                      }}
                    </For>
                  </tbody>
                </table>
              </div>
            </Show>
          </div>
        </Show>
      </Show>

      {/* Create template / flow modal */}
      <Modal
        open={createKind() !== null}
        onClose={() => setCreateKind(null)}
        title={createKind() === 'flow' ? 'Create Flow Template' : 'Create Checklist Template'}
        width="sm"
        footer={
          <>
            <button type="button" class="btn btn-sm" onClick={() => setCreateKind(null)}>
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={busy() || !createName().trim()}
              onClick={submitCreate}
            >
              OK
            </button>
          </>
        }
      >
        <form onSubmit={submitCreate} class="flex flex-col gap-2">
          <label class="text-xs" style={{ color: 'var(--text-muted)' }}>
            {createKind() === 'flow' ? 'Enter flow template name:' : 'Enter template name:'}
          </label>
          <input
            ref={(el) => (createInputRef = el)}
            type="text"
            class="input"
            placeholder="Template name"
            value={createName()}
            onInput={(e) => setCreateName(e.currentTarget.value)}
          />
        </form>
      </Modal>

      {/* Single delete confirmation */}
      <Confirm
        open={deleteTarget() !== null}
        danger
        title="Confirm Delete"
        message={deleteMessage()}
        confirmLabel="Delete"
        onCancel={() => setDeleteTarget(null)}
        onConfirm={confirmDelete}
      />

      {/* Bulk delete modal */}
      <BulkDeleteModal
        open={bulkOpen()}
        title={bulkConfig().title}
        rows={bulkConfig().rows}
        onDelete={(parentIds) => bulkConfig().onDelete(parentIds)}
        onClose={(changed) => {
          setBulkOpen(false);
          if (changed) loadAll();
        }}
      />
    </div>
  );
}
