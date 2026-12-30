import { createEffect, createMemo, createSignal, For, Index, onCleanup, Show, untrack } from 'solid-js';
import { ArrowLeft, Pencil, Play, Plus, Trash2, Check, X, AlertCircle } from 'lucide-solid';
import { checklistsApi, settingsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { nav, navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import Modal from '../components/Modal.jsx';
import Confirm from '../components/Confirm.jsx';

const VAR_RE = /\{([A-Za-z0-9_]+)\}/g;

const DELIMITERS = [
  { value: ' ', label: 'Space' },
  { value: ',', label: 'Comma' },
  { value: 'newline', label: 'New Line' },
  { value: 'none', label: 'None' },
];

const SPEED_PROFILES = [
  { value: 'stealth', label: 'Stealth' },
  { value: 'default', label: 'Default' },
  { value: 'fast', label: 'Fast' },
];

function detectVars(cmd) {
  const out = [];
  const seen = new Set();
  const text = String(cmd || '');
  VAR_RE.lastIndex = 0;
  let m;
  while ((m = VAR_RE.exec(text)) !== null) {
    const name = m[1];
    if (!seen.has(name)) {
      seen.add(name);
      out.push(name);
    }
  }
  return out;
}

function asPlainObj(v) {
  return v && typeof v === 'object' && !Array.isArray(v) ? structuredClone(v) : {};
}

function splitPattern(raw) {
  const s = String(raw ?? '');
  if (s.startsWith('cmd:')) {
    return { isCmd: true, text: s.slice(4) };
  }
  return { isCmd: false, text: s };
}

function joinPattern(isCmd, text) {
  return isCmd ? `cmd:${text}` : text;
}

function parseJsonObject(label, text) {
  const trimmed = String(text ?? '').trim();
  if (!trimmed) {
    return { ok: true, value: {} };
  }
  try {
    const parsed = JSON.parse(trimmed);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      return { ok: false, error: `${label} must be a JSON object` };
    }
    return { ok: true, value: parsed };
  } catch (err) {
    return { ok: false, error: `${label}: invalid JSON (${err?.message || 'parse error'})` };
  }
}

function prettyJson(v) {
  try {
    return JSON.stringify(asPlainObj(v), null, 2);
  } catch {
    return '{}';
  }
}

function normalizeDelimiter(d) {
  if (d === 'comma') return ',';
  if (d === 'space') return ' ';
  if (d === 'newline' || d === 'none' || d === ',' || d === ' ') return d;
  return ' ';
}

function speedBadgeStyle(profile) {
  if (profile === 'stealth') {
    return {
      color: '#60a5fa',
      'border-color': 'rgba(96, 165, 250, 0.45)',
      'background-color': 'rgba(96, 165, 250, 0.1)',
    };
  }
  if (profile === 'fast') {
    return {
      color: '#fb923c',
      'border-color': 'rgba(251, 146, 60, 0.45)',
      'background-color': 'rgba(251, 146, 60, 0.1)',
    };
  }
  return {
    color: 'var(--text-muted)',
    'border-color': 'var(--border)',
    'background-color': 'var(--surface-2)',
  };
}

function createEmptyForm() {
  return {
    itemId: null,
    name: '',
    commandTemplate: '',
    description: '',
    timeout: '',
    tags: '',
    enabled: true,
    outputRegex: [],
    variables: {},
    inputDefinitions: {},
    storagePolicy: {},
    parameterSchema: {},
    targetFilterText: '{}',
  };
}

function formFromItem(item) {
  const tagsArr = Array.isArray(item.tags) ? item.tags.filter((t) => typeof t === 'string') : [];
  const regexEntries =
    item.output_regex && typeof item.output_regex === 'object' && !Array.isArray(item.output_regex)
      ? Object.entries(item.output_regex).map(([k, v]) => ({
          key: k,
          value: typeof v === 'string' ? v : JSON.stringify(v),
        }))
      : [];
  return {
    itemId: item.id,
    name: item.name || '',
    commandTemplate: item.command_template || '',
    description: item.description || '',
    timeout: item.timeout > 0 ? String(item.timeout) : '',
    tags: tagsArr.join(', '),
    enabled: Boolean(item.enabled ?? true),
    outputRegex: regexEntries,
    variables: asPlainObj(item.variables),
    inputDefinitions: asPlainObj(item.input_definitions),
    storagePolicy: asPlainObj(item.storage_policy),
    parameterSchema: asPlainObj(item.parameter_schema),
    targetFilterText: prettyJson(item.target_filter),
  };
}

export default function GroupDetailScreen() {
  const live = useLive();

  const groupId = createMemo(() => {
    const id = nav().params?.id;
    return Number.isFinite(Number(id)) ? Number(id) : null;
  });

  const [group, setGroup] = createSignal(null);
  const [adDomainName, setAdDomainName] = createSignal(null);
  const [items, setItems] = createSignal([]);
  const [loading, setLoading] = createSignal(true);
  const [loadError, setLoadError] = createSignal(null);

  // Header group metadata editor
  const [groupDescDraft, setGroupDescDraft] = createSignal('');
  const [groupSpeedDraft, setGroupSpeedDraft] = createSignal('default');
  const [groupDirty, setGroupDirty] = createSignal(false);
  const [savingGroup, setSavingGroup] = createSignal(false);

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = createSignal(null);

  // Task Editor modal state
  const [editorOpen, setEditorOpen] = createSignal(false);
  const [editingId, setEditingId] = createSignal(null);
  const [name, setName] = createSignal('');
  const [commandTemplate, setCommandTemplate] = createSignal('');
  const [description, setDescription] = createSignal('');
  const [timeout, setTimeoutVal] = createSignal('');
  const [defaultTimeout, setDefaultTimeout] = createSignal(3600);
  const [tags, setTags] = createSignal('');
  const [enabled, setEnabled] = createSignal(true);
  const [outputRegex, setOutputRegex] = createSignal([]);
  const [variables, setVariables] = createSignal({});
  const [inputDefinitions, setInputDefinitions] = createSignal({});
  const [storagePolicy, setStoragePolicy] = createSignal({});
  const [parameterSchema, setParameterSchema] = createSignal({});
  const [targetFilterText, setTargetFilterText] = createSignal('{}');
  const [targetFilterOpen, setTargetFilterOpen] = createSignal(false);
  const [formError, setFormError] = createSignal(null);
  const [savingTask, setSavingTask] = createSignal(false);

  // Add pattern inline prompt
  const [addingPatternKey, setAddingPatternKey] = createSignal(null);

  // Live regex tester (backend Rust regex engine for D3 parity)
  const [testSample, setTestSample] = createSignal('');
  const [testResult, setTestResult] = createSignal(null);
  const [testError, setTestError] = createSignal(null);
  const [testingRegex, setTestingRegex] = createSignal(false);
  let testSeq = 0;

  let loadedForGroup = null;
  let lastLoadedGen = -1;
  let loadSeq = 0;
  let testTimer = null;

  onCleanup(() => {
    if (testTimer !== null) {
      clearTimeout(testTimer);
      testTimer = null;
    }
  });

  const detectedVars = createMemo(() => detectVars(commandTemplate()));
  const outputKeys = createMemo(() => outputRegex().map((e) => e.key));
  const targetFilterValidation = createMemo(() => parseJsonObject('target_filter', targetFilterText()));

  function applyForm(f) {
    setEditingId(f.itemId);
    setName(f.name);
    setCommandTemplate(f.commandTemplate);
    setDescription(f.description);
    setTimeoutVal(f.timeout);
    setTags(f.tags);
    setEnabled(f.enabled);
    setOutputRegex(f.outputRegex);
    setVariables(f.variables);
    setInputDefinitions(f.inputDefinitions);
    setStoragePolicy(f.storagePolicy);
    setParameterSchema(f.parameterSchema);
    setTargetFilterText(f.targetFilterText);
    const trimmedFilter = f.targetFilterText.trim();
    setTargetFilterOpen(trimmedFilter !== '' && trimmedFilter !== '{}');
    setFormError(null);
    setAddingPatternKey(null);
    setTestSample('');
    setTestResult(null);
    setTestError(null);
    setTestingRegex(false);
    testSeq += 1;
  }

  function refreshDefaultTimeout() {
    settingsApi.get().then((res) => {
      if (res?.default_timeout >= 1) setDefaultTimeout(res.default_timeout);
    }).catch(() => {});
  }

  function openNewTask() {
    refreshDefaultTimeout();
    applyForm(createEmptyForm());
    setEditorOpen(true);
  }

  function openEditTask(item) {
    refreshDefaultTimeout();
    applyForm(formFromItem(item));
    setEditorOpen(true);
  }

  function closeEditor() {
    if (savingTask()) return;
    setEditorOpen(false);
    setFormError(null);
    setAddingPatternKey(null);
  }

  function syncGroupDraft(g) {
    setGroupDescDraft(g?.description || '');
    setGroupSpeedDraft(g?.speed_profile || 'default');
    setGroupDirty(false);
  }

  async function loadGroup(id, opts = {}) {
    if (id == null) {
      toast.error('Template not found');
      navigate('/library', { replace: true });
      return;
    }
    const seq = ++loadSeq;
    if (!opts.silent) setLoading(true);
    try {
      const data = await checklistsApi.getGroup(id);
      if (seq !== loadSeq) return;
      const g = data?.group ?? data;
      setGroup(g);
      setAdDomainName(data?.ad_domain_name ?? null);
      setItems(Array.isArray(data?.items) ? data.items : []);
      setLoadError(null);
      if (!groupDirty() || opts.forceSyncDraft) {
        syncGroupDraft(g);
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      const msg = err?.message || String(err);
      if (err?.status === 404 || msg === 'Group not found' || /not found/i.test(msg)) {
        toast.error('Template not found');
        navigate('/library', { replace: true });
        return;
      }
      setLoadError(msg);
      if (!opts.silent) setGroup(null);
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  // Initial load & reload on group change or live generation bump (without clobbering open editor).
  createEffect(() => {
    const id = groupId();
    const gen = live.generation();
    if (loadedForGroup !== id) {
      loadedForGroup = id;
      lastLoadedGen = gen;
      setEditorOpen(false);
      setDeleteTarget(null);
      setGroupDirty(false);
      setLoadError(null);
      loadGroup(id, { forceSyncDraft: true });
      return;
    }
    // Skip background refresh while task editor modal is open so edits are never clobbered.
    if (!editorOpen() && gen !== lastLoadedGen) {
      lastLoadedGen = gen;
      loadGroup(id, { silent: true });
    }
  });

  // Live debounce backend regex tester while the editor modal is open with a sample.
  createEffect(() => {
    const open = editorOpen();
    const sample = testSample();
    // Track pattern values so editing a regex re-runs the tester.
    const patternCount = outputRegex().map((p) => `${p.key}\0${p.value}`).join('\n');
    if (testTimer !== null) {
      clearTimeout(testTimer);
      testTimer = null;
    }
    if (!open || !sample) {
      if (!sample) {
        setTestResult(null);
        setTestError(null);
      }
      return;
    }
    void patternCount;
    testTimer = setTimeout(() => {
      testTimer = null;
      untrack(() => runRegexTest());
    }, 300);
  });

  async function saveGroupMeta() {
    const id = groupId();
    if (id == null || savingGroup()) return;
    setSavingGroup(true);
    try {
      const desc = groupDescDraft().trim();
      const res = await checklistsApi.updateGroup(id, {
        description: desc ? desc : null,
        speed_profile: groupSpeedDraft(),
      });
      const updated = res?.group ?? {
        ...group(),
        description: desc ? desc : null,
        speed_profile: groupSpeedDraft(),
      };
      setGroup(updated);
      syncGroupDraft(updated);
      toast.info('Template updated');
    } catch (err) {
      toast.error(err?.message || 'Failed to update template');
    } finally {
      setSavingGroup(false);
    }
  }

  function updateSchemaField(key, field, value) {
    setParameterSchema((prev) => {
      const next = asPlainObj(prev);
      const entry = asPlainObj(next[key]);
      if (!entry.type) entry.type = 'string';
      entry[field] = value;
      next[key] = entry;
      return next;
    });
  }

  function confirmAddPattern() {
    const key = String(addingPatternKey() ?? '').trim();
    setAddingPatternKey(null);
    if (!key) return;
    setOutputRegex((prev) => {
      const idx = prev.findIndex((p) => p.key === key);
      if (idx !== -1) {
        const next = prev.slice();
        next[idx] = { key, value: '' };
        return next;
      }
      return [...prev, { key, value: '' }];
    });
  }

  function updatePatternAt(index, isCmd, text) {
    const joined = joinPattern(isCmd, text);
    setOutputRegex((prev) => {
      if (index < 0 || index >= prev.length) return prev;
      const next = prev.slice();
      next[index] = { key: prev[index].key, value: joined };
      return next;
    });
  }

  function removePattern(key) {
    setOutputRegex((prev) => prev.filter((p) => p.key !== key));
    setStoragePolicy((prev) => {
      const next = asPlainObj(prev);
      if (next.variable_mapping && typeof next.variable_mapping === 'object' && !Array.isArray(next.variable_mapping)) {
        const mapping = { ...next.variable_mapping };
        delete mapping[key];
        next.variable_mapping = mapping;
      }
      return next;
    });
  }

  function mappingOf(key) {
    const m = storagePolicy()?.variable_mapping;
    if (m && typeof m === 'object' && typeof m[key] === 'string') {
      return m[key];
    }
    return '';
  }

  function setMapping(key, varName) {
    setStoragePolicy((prev) => {
      const next = asPlainObj(prev);
      const mapping = asPlainObj(next.variable_mapping);
      if (!varName) {
        delete mapping[key];
      } else {
        mapping[key] = varName;
      }
      next.variable_mapping = mapping;
      return next;
    });
  }

  async function runRegexTest() {
    const sample = testSample();
    if (!sample) {
      setTestResult(null);
      setTestError(null);
      return;
    }
    const patternsObj = {};
    for (const entry of outputRegex()) {
      patternsObj[entry.key] = entry.value;
    }
    const seq = ++testSeq;
    setTestingRegex(true);
    setTestError(null);
    try {
      const res = await checklistsApi.testRegex(patternsObj, sample);
      if (seq !== testSeq) return;
      setTestResult(res);
    } catch (err) {
      if (seq !== testSeq) return;
      setTestResult(null);
      setTestError(err?.message || 'Regex test failed');
    } finally {
      if (seq === testSeq) setTestingRegex(false);
    }
  }

  const hasTestEntries = createMemo(() => {
    const r = testResult();
    if (!r) return false;
    const mc = r.matches ? Object.keys(r.matches).length : 0;
    const nc = r.notices ? Object.keys(r.notices).length : 0;
    const ec = r.errors ? Object.keys(r.errors).length : 0;
    return mc > 0 || nc > 0 || ec > 0;
  });

  function buildPatch() {
    if (!name().trim()) {
      return { ok: false, error: 'Task name is required' };
    }
    if (!commandTemplate().trim()) {
      return { ok: false, error: 'Command template is required' };
    }
    const rawTimeout = String(timeout() ?? '').trim();
    let parsedTimeout = 0;
    if (rawTimeout !== '') {
      if (!/^\d+$/.test(rawTimeout) || Number(rawTimeout) < 1) {
        return { ok: false, error: 'Timeout must be blank (global default) or an integer of at least 1 second' };
      }
      parsedTimeout = Number(rawTimeout);
    }
    const tf = targetFilterValidation();
    if (!tf.ok) {
      return { ok: false, error: tf.error };
    }
    const regexObj = {};
    for (const entry of outputRegex()) {
      regexObj[entry.key] = entry.value;
    }
    const tagList = tags()
      .split(',')
      .map((t) => t.trim())
      .filter(Boolean);
    const descVal = description().trim() ? description() : null;

    // Deliberately omit alert_patterns and finding_template so stored values stay untouched.
    return {
      ok: true,
      patch: {
        name: name(),
        command_template: commandTemplate(),
        description: descVal,
        timeout: parsedTimeout,
        tags: tagList,
        enabled: enabled(),
        output_regex: regexObj,
        variables: variables(),
        input_definitions: inputDefinitions(),
        storage_policy: storagePolicy(),
        parameter_schema: parameterSchema(),
        target_filter: tf.value,
      },
    };
  }

  async function saveTask() {
    const gid = groupId();
    if (gid == null || savingTask()) return;
    const built = buildPatch();
    if (!built.ok) {
      setFormError(built.error);
      return;
    }
    setFormError(null);
    setSavingTask(true);
    try {
      const id = editingId();
      if (id != null) {
        await checklistsApi.updateItem(id, built.patch);
        toast.info('Task updated');
      } else {
        await checklistsApi.createItem(gid, built.patch);
        toast.info('Task created');
      }
      setEditorOpen(false);
      await loadGroup(gid, { silent: true });
    } catch (err) {
      setFormError(err?.message || 'Failed to save task');
    } finally {
      setSavingTask(false);
    }
  }

  async function confirmDeleteTask() {
    const target = deleteTarget();
    setDeleteTarget(null);
    if (!target) return;
    try {
      await checklistsApi.deleteItem(target.id, true);
      toast.info('Task deleted');
      if (editingId() === target.id) {
        setEditorOpen(false);
      }
      await loadGroup(groupId(), { silent: true });
    } catch (err) {
      toast.error(err?.message || 'Failed to delete task');
    }
  }

  return (
    <div class="flex flex-col gap-4">
      <Show when={loading() && !group() && !loadError()}>
        <div class="card p-6 text-sm" style={{ color: 'var(--text-muted)' }}>
          Loading template...
        </div>
      </Show>

      <Show when={loadError() && !group()}>
        <div class="card flex flex-col gap-3 p-4">
          <div class="flex items-center gap-2 text-sm" style={{ color: 'var(--danger)' }}>
            <AlertCircle class="h-4 w-4 shrink-0" />
            <span>{loadError()}</span>
          </div>
          <div class="flex items-center gap-2">
            <button type="button" class="btn btn-sm" onClick={() => navigate('/library')}>
              <ArrowLeft class="h-3.5 w-3.5" />
              Library
            </button>
            <button type="button" class="btn btn-primary btn-sm" onClick={() => loadGroup(groupId(), { forceSyncDraft: true })}>
              Retry
            </button>
          </div>
        </div>
      </Show>

      <Show when={group()}>
        {(g) => (
          <>
            {/* Header */}
            <div class="card p-4">
              <div class="flex flex-wrap items-start justify-between gap-3">
                <div class="flex min-w-0 flex-1 items-start gap-3">
                  <button
                    type="button"
                    class="btn btn-sm shrink-0"
                    onClick={() => navigate('/library')}
                  >
                    <ArrowLeft class="h-3.5 w-3.5" />
                    Library
                  </button>
                  <div class="min-w-0 flex-1">
                    <div class="flex flex-wrap items-center gap-2">
                      <h1 class="truncate text-lg font-semibold" style={{ color: 'var(--text)' }}>
                        {g().name}
                      </h1>
                      <span
                        class="inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-medium capitalize"
                        style={speedBadgeStyle(g().speed_profile || 'default')}
                      >
                        {g().speed_profile || 'default'}
                      </span>
                      <Show when={adDomainName()}>
                        <span
                          class="inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-medium"
                          style={{
                            color: 'var(--purple)',
                            'border-color': 'rgba(168, 85, 247, 0.4)',
                            'background-color': 'rgba(168, 85, 247, 0.08)',
                          }}
                        >
                          {adDomainName()}
                        </span>
                      </Show>
                    </div>
                    <p class="mt-0.5 text-xs" style={{ color: 'var(--text-muted)' }}>
                      Template Configuration · {items().length} {items().length === 1 ? 'task' : 'tasks'}
                    </p>
                  </div>
                </div>

                <button type="button" class="btn btn-primary btn-sm shrink-0" onClick={openNewTask}>
                  <Plus class="h-3.5 w-3.5" />
                  Add Task
                </button>
              </div>

              {/* Editable description & speed profile */}
              <div
                class="mt-3 flex flex-wrap items-end gap-3 border-t pt-3"
                style={{ 'border-color': 'var(--border)' }}
              >
                <div class="min-w-[220px] flex-1">
                  <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                    Description
                  </label>
                  <input
                    type="text"
                    class="input text-xs"
                    placeholder="Optional template description..."
                    value={groupDescDraft()}
                    onInput={(e) => {
                      setGroupDescDraft(e.currentTarget.value);
                      setGroupDirty(true);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && groupDirty()) {
                        e.preventDefault();
                        saveGroupMeta();
                      }
                    }}
                  />
                </div>
                <div class="w-36">
                  <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                    Speed Profile
                  </label>
                  <select
                    class="input text-xs"
                    value={groupSpeedDraft()}
                    onChange={(e) => {
                      setGroupSpeedDraft(e.currentTarget.value);
                      setGroupDirty(true);
                    }}
                  >
                    <For each={SPEED_PROFILES}>
                      {(sp) => (
                        <option value={sp.value} selected={sp.value === groupSpeedDraft()}>
                          {sp.label}
                        </option>
                      )}
                    </For>
                  </select>
                </div>
                <Show when={groupDirty()}>
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="btn btn-primary btn-sm"
                      disabled={savingGroup()}
                      onClick={saveGroupMeta}
                    >
                      <Check class="h-3.5 w-3.5" />
                      {savingGroup() ? 'Saving...' : 'Save'}
                    </button>
                    <button
                      type="button"
                      class="btn btn-sm"
                      disabled={savingGroup()}
                      onClick={() => syncGroupDraft(g())}
                    >
                      <X class="h-3.5 w-3.5" />
                      Revert
                    </button>
                  </div>
                </Show>
              </div>
            </div>

            {/* Task list */}
            <Show
              when={items().length > 0}
              fallback={
                <div class="card flex flex-col items-center justify-center gap-3 p-10 text-center">
                  <p class="text-sm" style={{ color: 'var(--text-muted)' }}>
                    No tasks defined yet.
                  </p>
                  <button type="button" class="btn btn-primary btn-sm" onClick={openNewTask}>
                    <Plus class="h-3.5 w-3.5" />
                    Add Task
                  </button>
                </div>
              }
            >
              <div class="flex flex-col gap-2">
                <For each={items()}>
                  {(entry, idx) => {
                    const item = () => entry?.item ?? entry;
                    const outputKeyList = () => {
                      const reg = item().output_regex;
                      return reg && typeof reg === 'object' && !Array.isArray(reg) ? Object.keys(reg) : [];
                    };
                    const isEditing = () => editorOpen() && editingId() === item().id;
                    return (
                      <div
                        class="card flex flex-col gap-2 p-3"
                        style={
                          isEditing()
                            ? { 'border-color': 'var(--accent)' }
                            : undefined
                        }
                      >
                        <div class="flex flex-wrap items-center justify-between gap-2">
                          <div class="flex min-w-0 items-center gap-2">
                            <span class="font-mono text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
                              #{idx() + 1}
                            </span>
                            <button
                              type="button"
                              class="truncate text-left text-sm font-semibold hover:underline"
                              style={{ color: 'var(--text)' }}
                              onClick={() => openEditTask(item())}
                            >
                              {item().name}
                            </button>
                            <span
                              class="inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-medium"
                              style={
                                item().enabled
                                  ? {
                                      color: 'var(--success)',
                                      'border-color': 'rgba(16, 185, 129, 0.4)',
                                      'background-color': 'rgba(16, 185, 129, 0.08)',
                                    }
                                  : {
                                      color: 'var(--text-muted)',
                                      'border-color': 'var(--border)',
                                      'background-color': 'var(--surface-2)',
                                    }
                              }
                            >
                              {item().enabled ? 'Enabled' : 'Disabled'}
                            </span>
                            <Show when={item().timeout > 0}>
                              <span
                                class="rounded border px-1.5 py-0.5 font-mono text-[11px] tabular-nums"
                                style={{
                                  color: 'var(--text-muted)',
                                  'border-color': 'var(--border)',
                                  'background-color': 'var(--surface-2)',
                                }}
                              >
                                {item().timeout}s
                              </span>
                            </Show>
                          </div>

                          <div class="flex shrink-0 items-center gap-1.5">
                            <button
                              type="button"
                              class="btn btn-sm"
                              onClick={() => openEditTask(item())}
                            >
                              <Pencil class="h-3 w-3" />
                              Edit
                            </button>
                            <button
                              type="button"
                              class="btn btn-sm"
                              style={{ color: 'var(--danger)' }}
                              onClick={() => setDeleteTarget(item())}
                            >
                              <Trash2 class="h-3 w-3" />
                              Delete
                            </button>
                          </div>
                        </div>

                        <Show when={item().description}>
                          <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                            {item().description}
                          </p>
                        </Show>

                        <div
                          class="overflow-x-auto rounded border px-2 py-1 font-mono text-xs"
                          style={{
                            color: 'var(--accent)',
                            'border-color': 'var(--border)',
                            'background-color': 'var(--surface-2)',
                          }}
                        >
                          {item().command_template}
                        </div>

                        <Show when={outputKeyList().length > 0}>
                          <div class="flex flex-wrap items-center gap-1.5">
                            <span class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                              Outputs:
                            </span>
                            <For each={outputKeyList()}>
                              {(k) => (
                                <span
                                  class="rounded-full border px-2 py-0.5 font-mono text-[11px]"
                                  style={{
                                    color: 'var(--text-muted)',
                                    'border-color': 'var(--border)',
                                    'background-color': 'var(--surface)',
                                  }}
                                >
                                  {k}
                                </span>
                              )}
                            </For>
                          </div>
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </div>
            </Show>
          </>
        )}
      </Show>

      {/* Delete confirmation */}
      <Confirm
        open={deleteTarget() != null}
        title="Delete Task"
        message={`Delete task "${deleteTarget()?.name || ''}"? This cannot be undone.`}
        confirmLabel="Delete"
        danger
        onConfirm={confirmDeleteTask}
        onCancel={() => setDeleteTarget(null)}
      />

      {/* Full Task Editor Modal (F3, D3, F30 Escape) */}
      <Modal
        open={editorOpen()}
        onClose={closeEditor}
        title={editingId() != null ? 'Edit Task' : 'New Task'}
        width="xl"
        footer={
          <div class="flex w-full flex-wrap items-center justify-between gap-2">
            <div class="min-w-0 flex-1 text-xs" style={{ color: 'var(--danger)' }}>
              <Show when={formError()}>
                <span>{formError()}</span>
              </Show>
            </div>
            <div class="flex shrink-0 items-center gap-2">
              <button type="button" class="btn btn-sm" disabled={savingTask()} onClick={closeEditor}>
                Cancel
              </button>
              <button type="button" class="btn btn-primary btn-sm" disabled={savingTask()} onClick={saveTask}>
                {savingTask() ? 'Saving...' : 'Save Task'}
              </button>
            </div>
          </div>
        }
      >
        <div class="flex flex-col gap-4">
          {/* Core & F3 metadata fields */}
          <div class="flex flex-col gap-3">
            <div>
              <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text)' }}>
                Task Name <span style={{ color: 'var(--danger)' }}>*</span>
              </label>
              <input
                type="text"
                class="input"
                placeholder="e.g. Nmap Service Scan"
                value={name()}
                onInput={(e) => setName(e.currentTarget.value)}
              />
            </div>

            <div>
              <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text)' }}>
                Command Template <span style={{ color: 'var(--danger)' }}>*</span>{' '}
                <span class="font-normal" style={{ color: 'var(--text-muted)' }}>
                  (use {'{var}'} for variables)
                </span>
              </label>
              <textarea
                class="input font-mono text-xs"
                rows={3}
                placeholder="nmap -p {ports} {target}"
                value={commandTemplate()}
                onInput={(e) => setCommandTemplate(e.currentTarget.value)}
              />
            </div>

            <div>
              <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text)' }}>
                Description
              </label>
              <textarea
                class="input text-xs"
                rows={2}
                placeholder="Optional description..."
                value={description()}
                onInput={(e) => setDescription(e.currentTarget.value)}
              />
            </div>

            <div class="flex flex-wrap items-end gap-4">
              <div class="w-40">
                <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text)' }}>
                  Timeout (s)
                </label>
                <input
                  type="text"
                  inputmode="numeric"
                  class="input font-mono text-xs tabular-nums"
                  placeholder={`Default (${defaultTimeout()}s)`}
                  value={timeout()}
                  onInput={(e) => setTimeoutVal(e.currentTarget.value)}
                />
              </div>

              <label class="mb-1.5 flex cursor-pointer items-center gap-2 text-xs font-medium" style={{ color: 'var(--text)' }}>
                <input
                  type="checkbox"
                  checked={enabled()}
                  onChange={(e) => setEnabled(e.currentTarget.checked)}
                />
                Enabled
              </label>

              <div class="min-w-[200px] flex-1">
                <label class="mb-1 block text-xs font-medium" style={{ color: 'var(--text)' }}>
                  Tags{' '}
                  <span class="font-normal" style={{ color: 'var(--text-muted)' }}>
                    (comma separated)
                  </span>
                </label>
                <input
                  type="text"
                  class="input text-xs"
                  placeholder="enum, smb, fast"
                  value={tags()}
                  onInput={(e) => setTags(e.currentTarget.value)}
                />
              </div>
            </div>
          </div>

          {/* Variable Configuration (parameter_schema) */}
          <Show when={detectedVars().length > 0}>
            <section class="card flex flex-col gap-2 p-3">
              <div>
                <h3 class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                  Variable Configuration
                </h3>
                <p class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                  Configure how detected {'{var}'} placeholders are passed to the shell.
                </p>
              </div>

              <div class="flex flex-col gap-2">
                <For each={detectedVars()}>
                  {(key) => {
                    const cfg = () => parameterSchema()?.[key] || {};
                    const varType = () => (cfg().type === 'file' ? 'file' : 'string');
                    const delim = () => normalizeDelimiter(cfg().delimiter);
                    const ext = () => (typeof cfg().extension === 'string' ? cfg().extension : '');
                    return (
                      <div class="flex flex-wrap items-center gap-2">
                        <span
                          class="w-32 shrink-0 truncate font-mono text-xs font-medium"
                          style={{ color: 'var(--accent)' }}
                          title={key}
                        >
                          {key}
                        </span>
                        <select
                          class="input w-36 text-xs"
                          value={varType()}
                          onChange={(e) => updateSchemaField(key, 'type', e.currentTarget.value)}
                        >
                          <option value="string">String (Raw)</option>
                          <option value="file">File (Path)</option>
                        </select>
                        <Show
                          when={varType() === 'string'}
                          fallback={
                            <div class="flex items-center gap-1.5">
                              <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                                Ext:
                              </span>
                              <input
                                type="text"
                                class="input w-24 font-mono text-xs"
                                placeholder=".txt"
                                value={ext()}
                                onInput={(e) => updateSchemaField(key, 'extension', e.currentTarget.value)}
                              />
                            </div>
                          }
                        >
                          <div class="flex items-center gap-1.5">
                            <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                              Delimiter:
                            </span>
                            <select
                              class="input w-32 text-xs"
                              value={delim()}
                              onChange={(e) => updateSchemaField(key, 'delimiter', e.currentTarget.value)}
                            >
                              <For each={DELIMITERS}>
                                {(d) => (
                                  <option value={d.value} selected={d.value === delim()}>
                                    {d.label}
                                  </option>
                                )}
                              </For>
                            </select>
                          </div>
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </div>
            </section>
          </Show>

          {/* Output Extraction + Live Regex Tester */}
          <section class="card flex flex-col gap-3 p-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <h3 class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                Output Extraction
              </h3>
              <Show when={addingPatternKey() === null}>
                <button
                  type="button"
                  class="btn btn-sm"
                  onClick={() => setAddingPatternKey('')}
                >
                  <Plus class="h-3 w-3" />
                  Add Pattern
                </button>
              </Show>
            </div>

            <Show when={addingPatternKey() !== null}>
              <div class="flex flex-wrap items-center gap-2 rounded border p-2" style={{ 'background-color': 'var(--surface-2)', 'border-color': 'var(--border)' }}>
                <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                  Variable name:
                </span>
                <input
                  type="text"
                  class="input w-48 font-mono text-xs"
                  placeholder="e.g. open_ports"
                  value={addingPatternKey() || ''}
                  autofocus
                  onInput={(e) => setAddingPatternKey(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      confirmAddPattern();
                    } else if (e.key === 'Escape') {
                      e.preventDefault();
                      e.stopPropagation();
                      setAddingPatternKey(null);
                    }
                  }}
                />
                <button type="button" class="btn btn-primary btn-sm" onClick={confirmAddPattern}>
                  Add
                </button>
                <button type="button" class="btn btn-sm" onClick={() => setAddingPatternKey(null)}>
                  Cancel
                </button>
              </div>
            </Show>

            <Show
              when={outputRegex().length > 0}
              fallback={
                <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                  No patterns defined.
                </p>
              }
            >
              <div class="flex flex-col gap-2">
                <Index each={outputRegex()}>
                  {(entry, index) => {
                    const parts = () => splitPattern(entry().value);
                    return (
                      <div class="flex flex-wrap items-center gap-2">
                        <span
                          class="w-28 shrink-0 truncate font-mono text-xs font-medium"
                          style={{ color: 'var(--accent)' }}
                          title={entry().key}
                        >
                          {entry().key}
                        </span>
                        <select
                          class="input w-28 shrink-0 text-xs"
                          value={parts().isCmd ? 'cmd' : 'regex'}
                          onChange={(e) =>
                            updatePatternAt(index, e.currentTarget.value === 'cmd', parts().text)
                          }
                        >
                          <option value="regex">Regex</option>
                          <option value="cmd">Command</option>
                        </select>
                        <input
                          type="text"
                          class="input min-w-[160px] flex-1 font-mono text-xs"
                          placeholder={parts().isCmd ? 'grep ... | cut ...' : 'Regex pattern...'}
                          value={parts().text}
                          onInput={(e) =>
                            updatePatternAt(index, parts().isCmd, e.currentTarget.value)
                          }
                        />
                        <button
                          type="button"
                          class="btn btn-sm shrink-0"
                          style={{ color: 'var(--danger)' }}
                          onClick={() => removePattern(entry().key)}
                        >
                          Delete
                        </button>
                      </div>
                    );
                  }}
                </Index>
              </div>
            </Show>

            {/* Live Regex Tester (Rust backend regex engine for D3 parity) */}
            <div class="border-t pt-3" style={{ 'border-color': 'var(--border)' }}>
              <div class="mb-2 flex items-center justify-between gap-2">
                <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                  Regex Tester
                </span>
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={testingRegex() || !testSample()}
                  onClick={runRegexTest}
                >
                  <Play class="h-3 w-3" />
                  {testingRegex() ? 'Testing...' : 'Run Test'}
                </button>
              </div>

              <div class="grid grid-cols-1 gap-2 md:grid-cols-2">
                <textarea
                  class="input font-mono text-xs"
                  rows={5}
                  placeholder="Paste sample output here..."
                  value={testSample()}
                  onInput={(e) => setTestSample(e.currentTarget.value)}
                />
                <div
                  class="flex max-h-40 flex-col gap-2 overflow-y-auto rounded border p-2 font-mono text-xs"
                  style={{ 'background-color': 'var(--surface-2)', 'border-color': 'var(--border)' }}
                >
                  <Show when={testError()}>
                    <div style={{ color: 'var(--danger)' }}>{testError()}</div>
                  </Show>

                  <Show when={!testError() && !testResult()}>
                    <span style={{ color: 'var(--text-muted)' }}>Results will appear here...</span>
                  </Show>

                  <Show when={!testError() && testResult() && !hasTestEntries()}>
                    <span style={{ color: 'var(--text-muted)' }}>No matches.</span>
                  </Show>

                  <Show when={!testError() && testResult()}>
                    {(res) => (
                      <>
                        <For each={Object.entries(res().matches || {})}>
                          {([k, vals]) => (
                            <div class="flex flex-col gap-0.5">
                              <span class="font-semibold" style={{ color: 'var(--accent)' }}>
                                {k}:
                              </span>
                              <div class="flex flex-wrap gap-1">
                                <For each={Array.isArray(vals) ? vals : [vals]}>
                                  {(v) => (
                                    <span
                                      class="rounded border px-1.5 py-0.5"
                                      style={{
                                        color: 'var(--success)',
                                        'border-color': 'rgba(16, 185, 129, 0.35)',
                                        'background-color': 'rgba(16, 185, 129, 0.08)',
                                      }}
                                    >
                                      {String(v)}
                                    </span>
                                  )}
                                </For>
                              </div>
                            </div>
                          )}
                        </For>

                        <For each={Object.entries(res().notices || {})}>
                          {([k, msg]) => (
                            <div>
                              <span class="font-semibold" style={{ color: 'var(--warning)' }}>
                                {k}:{' '}
                              </span>
                              <span style={{ color: 'var(--text-muted)' }}>{String(msg)}</span>
                            </div>
                          )}
                        </For>

                        <For each={Object.entries(res().errors || {})}>
                          {([k, msg]) => (
                            <div style={{ color: 'var(--danger)' }}>
                              <span class="font-semibold">{k}: </span>
                              <span>{String(msg)}</span>
                            </div>
                          )}
                        </For>
                      </>
                    )}
                  </Show>
                </div>
              </div>
            </div>
          </section>

          {/* Variable Storage Mapping */}
          <section class="card flex flex-col gap-2 p-3">
            <div>
              <h3 class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                Variable Storage
              </h3>
              <p class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                Map extracted outputs to Project Variables (clear to remove mapping).
              </p>
            </div>

            <Show
              when={outputKeys().length > 0}
              fallback={
                <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                  Define output patterns first.
                </p>
              }
            >
              <div class="flex flex-col gap-2">
                <For each={outputKeys()}>
                  {(key) => (
                    <div class="flex items-center gap-2">
                      <span
                        class="w-28 shrink-0 truncate font-mono text-xs"
                        style={{ color: 'var(--text)' }}
                        title={key}
                      >
                        {key}
                      </span>
                      <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                        →
                      </span>
                      <input
                        type="text"
                        class="input flex-1 font-mono text-xs"
                        placeholder={`Defaults to ${key}`}
                        value={mappingOf(key)}
                        onInput={(e) => setMapping(key, e.currentTarget.value)}
                      />
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </section>

          {/* target_filter JSON editor */}
          <section class="card overflow-hidden">
            <button
              type="button"
              class="flex w-full items-center justify-between px-3 py-2 text-left text-xs font-semibold"
              style={{ color: 'var(--text)', 'background-color': 'var(--surface-2)' }}
              onClick={() => setTargetFilterOpen((o) => !o)}
            >
              <span>Target Filter (JSON)</span>
              <div class="flex items-center gap-2">
                <Show when={!targetFilterValidation().ok}>
                  <span class="font-normal" style={{ color: 'var(--danger)' }}>
                    Invalid JSON
                  </span>
                </Show>
                <span class="font-normal" style={{ color: 'var(--text-muted)' }}>
                  {targetFilterOpen() ? 'Hide' : 'Show'}
                </span>
              </div>
            </button>
            <Show when={targetFilterOpen()}>
              <div class="flex flex-col gap-1.5 border-t p-3" style={{ 'border-color': 'var(--border)' }}>
                <p class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                  {'e.g. {"tags": ["smb"]}, used to resolve {targets}'}
                </p>
                <textarea
                  class="input font-mono text-xs"
                  rows={4}
                  placeholder="{}"
                  style={
                    !targetFilterValidation().ok
                      ? { 'border-color': 'var(--danger)' }
                      : undefined
                  }
                  value={targetFilterText()}
                  onInput={(e) => setTargetFilterText(e.currentTarget.value)}
                />
                <Show when={!targetFilterValidation().ok}>
                  <p class="text-[11px]" style={{ color: 'var(--danger)' }}>
                    {targetFilterValidation().error}
                  </p>
                </Show>
              </div>
            </Show>
          </section>
        </div>
      </Modal>
    </div>
  );
}
