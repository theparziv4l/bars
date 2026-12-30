import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import {
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  Download,
  ExternalLink,
  Loader2,
  Pencil,
  Play,
  Radar,
  Search,
  Settings,
  Square,
  Terminal,
  Trash2,
  X,
} from 'lucide-solid';
import {
  adDomainsApi,
  checklistsApi,
  executionsApi,
  flowsApi,
  hostsApi,
  projectsApi,
} from '../lib/api.js';
import { consumeOpenTab, nav, navigate } from '../lib/router.js';
import { useLive } from '../lib/ws.js';
import { toast } from '../lib/toast.js';
import Modal from '../components/Modal.jsx';
import Confirm from '../components/Confirm.jsx';
import BulkDeleteModal from '../components/BulkDeleteModal.jsx';
import StatusBadge from '../components/StatusBadge.jsx';
import OutputViewer from '../components/OutputViewer.jsx';
import AdDomainsPanel from '../components/AdDomainsPanel.jsx';
import VariablesPanel from '../components/VariablesPanel.jsx';
import AssetsPanel from '../components/AssetsPanel';
import FlowRunModal from '../components/FlowRunModal.jsx';

const TERMINAL_STATUSES = new Set(['completed', 'failed', 'timeout', 'cancelled']);

const STATUS_FILTERS = [
  { value: 'all', label: 'All statuses' },
  { value: 'not_started', label: 'Not started' },
  { value: 'running', label: 'Running' },
  { value: 'completed', label: 'Completed' },
  { value: 'failed', label: 'Failed / timeout' },
  { value: 'cancelled', label: 'Cancelled' },
];

function ipSortTuple(ip) {
  const s = String(ip || '').trim();
  if (!s) return [2, 0, 0, 0, 0, ''];
  const parts = s.split('.');
  if (parts.length === 4 && parts.every((p) => /^\d{1,3}$/.test(p))) {
    const nums = parts.map(Number);
    if (nums.every((n) => n >= 0 && n <= 255)) {
      return [0, nums[0], nums[1], nums[2], nums[3], s];
    }
  }
  return [1, 0, 0, 0, 0, s.toLowerCase()];
}

function compareIp(a, b) {
  const ka = ipSortTuple(a);
  const kb = ipSortTuple(b);
  for (let i = 0; i < 5; i++) {
    if (ka[i] !== kb[i]) return ka[i] - kb[i];
  }
  return ka[5] < kb[5] ? -1 : ka[5] > kb[5] ? 1 : 0;
}

function validTab(hint) {
  if (hint === 'checklist' || hint === 'flows' || hint === 'assets' || hint === 'variables') {
    return hint;
  }
  return null;
}

function datePart(ts) {
  if (!ts) return '';
  return String(ts).slice(0, 10);
}

function varText(v) {
  if (typeof v === 'string') return v;
  if (v === null || v === undefined) return '';
  if (Array.isArray(v)) return v.map(varText).join(',');
  if (typeof v === 'object') {
    try {
      return JSON.stringify(v);
    } catch {
      return String(v);
    }
  }
  return String(v);
}

function targetVarKey(itemVars) {
  if (itemVars && typeof itemVars === 'object' && !Array.isArray(itemVars)) {
    const keys = Object.keys(itemVars);
    const match = keys.find((k) => k.includes('target') || k.includes('scope'));
    if (match) return match;
  }
  return 'target';
}

function hostDisplay(h) {
  return h.hostname || h.fqdn || h.ip_address || h.display_name || `Host #${h.id}`;
}

function hostDomain(h) {
  const d = h?.extra_data?.domain;
  return typeof d === 'string' && d.trim() ? d.trim() : '';
}

function hostTags(h) {
  return Array.isArray(h?.tags) ? h.tags.filter((t) => typeof t === 'string' && t) : [];
}

function statusMatches(filterVal, statusRaw) {
  if (filterVal === 'all') return true;
  const s = statusRaw ? String(statusRaw).toLowerCase() : '';
  if (filterVal === 'not_started') return !s;
  if (filterVal === 'running') return s === 'pending' || s === 'running';
  if (filterVal === 'completed') return s === 'completed';
  if (filterVal === 'failed') return s === 'failed' || s === 'timeout';
  if (filterVal === 'cancelled') return s === 'cancelled';
  return true;
}

function itemMatchesFilter(groupName, itemView, words, statusFilter) {
  if (!statusMatches(statusFilter, itemView.last_status)) return false;
  if (words.length === 0) return true;
  const item = itemView.item || {};
  const hay = `${groupName}\n${item.name || ''}\n${item.description || ''}\n${item.command_template || ''}`.toLowerCase();
  return words.every((w) => hay.includes(w));
}

function isBatchRunning(batch) {
  return Boolean(batch && !TERMINAL_STATUSES.has(String(batch.status || '').toLowerCase()));
}

function batchToneStyle(batch) {
  const total = Number(batch?.total || 0);
  const completed = Number(batch?.completed || 0);
  const successful = Number(batch?.successful || 0);
  const running = isBatchRunning(batch);
  const allDone = completed >= total && total > 0;
  const hasFails = completed > successful;
  if (!running && allDone && !hasFails) {
    return {
      color: 'var(--success)',
      'background-color': 'rgba(16, 185, 129, 0.16)',
      'border-color': 'rgba(16, 185, 129, 0.4)',
    };
  }
  if (!running && hasFails) {
    return {
      color: 'var(--warning)',
      'background-color': 'rgba(245, 158, 11, 0.16)',
      'border-color': 'rgba(245, 158, 11, 0.4)',
    };
  }
  return {
    color: 'var(--accent)',
    'background-color': 'rgba(59, 130, 246, 0.16)',
    'border-color': 'rgba(59, 130, 246, 0.4)',
  };
}

function speedBadge(profile) {
  if (!profile || profile === 'default') return null;
  if (profile === 'stealth') {
    return {
      label: 'Stealth',
      style: {
        color: 'var(--accent)',
        'background-color': 'rgba(59, 130, 246, 0.15)',
        'border-color': 'rgba(59, 130, 246, 0.4)',
      },
    };
  }
  return {
    label: 'Fast',
    style: {
      color: 'var(--orange)',
      'background-color': 'rgba(251, 146, 60, 0.15)',
      'border-color': 'rgba(251, 146, 60, 0.4)',
    },
  };
}

function statusDot(status) {
  const s = status ? String(status).toLowerCase() : '';
  if (s === 'running' || s === 'pending') {
    return <Loader2 class="h-3.5 w-3.5 shrink-0 animate-spin" style={{ color: 'var(--accent)' }} />;
  }
  if (s === 'completed') {
    return <span class="h-2.5 w-2.5 shrink-0 rounded-full" style={{ 'background-color': 'var(--success)' }} />;
  }
  if (s === 'failed') {
    return <span class="h-2.5 w-2.5 shrink-0 rounded-full" style={{ 'background-color': 'var(--danger)' }} />;
  }
  if (s === 'timeout' || s === 'paused') {
    return <span class="h-2.5 w-2.5 shrink-0 rounded-full" style={{ 'background-color': 'var(--warning)' }} />;
  }
  return (
    <span
      class="h-2.5 w-2.5 shrink-0 rounded-full border"
      style={{ 'border-color': 'var(--text-muted)' }}
    />
  );
}

// ------------------------------------------------------------ ExecuteModal

function ExecuteModal(props) {
  const [vars, setVars] = createSignal({});
  const [editingCmd, setEditingCmd] = createSignal(false);
  const [tempCmd, setTempCmd] = createSignal('');
  const [varsOpen, setVarsOpen] = createSignal(false);
  const [hosts, setHosts] = createSignal([]);
  const [hostsLoading, setHostsLoading] = createSignal(false);
  const [selected, setSelected] = createSignal([]);
  const [search, setSearch] = createSignal('');
  const [domainFilter, setDomainFilter] = createSignal('');
  const [submitting, setSubmitting] = createSignal(false);

  let loadSeq = 0;

  createEffect(() => {
    const open = Boolean(props.open);
    const item = props.item;
    const pid = props.projectId;
    if (!open || !item) return;

    const initialVars =
      item.variables && typeof item.variables === 'object' && !Array.isArray(item.variables)
        ? { ...item.variables }
        : {};
    const initialTags = Array.isArray(item.target_filter?.tags)
      ? item.target_filter.tags.filter((t) => typeof t === 'string' && t)
      : [];
    if (initialTags.length > 0) {
      initialVars.target_filter_tags = initialTags;
    }

    setVars(initialVars);
    setTempCmd(item.command_template || '');
    setEditingCmd(false);
    setVarsOpen(false);
    setSelected([]);
    setSearch('');
    setDomainFilter('');
    setSubmitting(false);
    setHosts([]);

    if (pid == null) return;
    const seq = ++loadSeq;
    setHostsLoading(true);
    hostsApi
      .list(pid, { excluded: false })
      .then((res) => {
        if (seq !== loadSeq) return;
        const list = (Array.isArray(res?.hosts) ? res.hosts : []).filter((h) => !h.excluded);
        list.sort((a, b) => compareIp(a.ip_address, b.ip_address));
        setHosts(list);
      })
      .catch(() => {
        if (seq !== loadSeq) return;
        toast.error('Failed to load hosts for target selection');
        setHosts([]);
      })
      .finally(() => {
        if (seq === loadSeq) setHostsLoading(false);
      });
  });

  const itemVarEntries = createMemo(() => {
    const v = props.item?.variables;
    if (!v || typeof v !== 'object' || Array.isArray(v)) return [];
    return Object.entries(v);
  });

  const allTags = createMemo(() => {
    const set = new Set();
    for (const h of hosts()) {
      for (const t of hostTags(h)) set.add(t);
    }
    return Array.from(set).sort();
  });

  const allDomains = createMemo(() => {
    const set = new Set();
    for (const h of hosts()) {
      const d = hostDomain(h);
      if (d) set.add(d);
    }
    return Array.from(set).sort();
  });

  const selectedTags = createMemo(() => {
    const raw = vars().target_filter_tags;
    return Array.isArray(raw) ? raw.filter((t) => typeof t === 'string') : [];
  });

  const tagMatchCount = createMemo(() => {
    const tags = selectedTags();
    if (tags.length === 0) return 0;
    const tagSet = new Set(tags);
    return hosts().filter((h) => hostTags(h).some((t) => tagSet.has(t))).length;
  });

  const tagHintText = createMemo(() => {
    const tCount = selectedTags().length;
    const mCount = tagMatchCount();
    if (tCount === 0) {
      return 'Select tags to target hosts. Targets will be resolved at run time.';
    }
    return `${mCount} host${mCount === 1 ? '' : 's'} match selected tag${tCount === 1 ? '' : 's'}. Targets resolved at run time.`;
  });

  const filteredByTagAndDomain = createMemo(() => {
    const tags = selectedTags();
    const tagSet = tags.length > 0 ? new Set(tags) : null;
    const dom = domainFilter();
    return hosts().filter((h) => {
      if (tagSet && !hostTags(h).some((t) => tagSet.has(t))) return false;
      if (dom && hostDomain(h) !== dom) return false;
      return true;
    });
  });

  const shownHosts = createMemo(() => {
    const q = search().trim().toLowerCase();
    const base = filteredByTagAndDomain();
    if (!q) return base;
    return base.filter((h) => {
      const disp = hostDisplay(h).toLowerCase();
      const ip = String(h.ip_address || '').toLowerCase();
      return disp.includes(q) || ip.includes(q);
    });
  });

  const selectedSet = createMemo(() => new Set(selected()));
  const targetKey = createMemo(() => targetVarKey(props.item?.variables));
  const isCmdModified = createMemo(() => {
    const tmpl = props.item?.command_template || '';
    const cur = tempCmd();
    return cur.length > 0 && cur !== tmpl;
  });

  function syncTargetVar(nextSelected) {
    const set = new Set(nextSelected);
    const values = hosts()
      .filter((h) => set.has(h.id))
      .map((h) => (String(h.ip_address || '').trim() ? String(h.ip_address).trim() : hostDisplay(h)));
    const key = targetKey();
    setVars((prev) => ({ ...prev, [key]: values }));
  }

  function toggleTag(tag) {
    const current = selectedTags();
    const next = current.includes(tag) ? current.filter((t) => t !== tag) : [...current, tag];
    setVars((prev) => ({ ...prev, target_filter_tags: next }));
  }

  function toggleHost(id) {
    const prev = selected();
    const next = prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id];
    setSelected(next);
    syncTargetVar(next);
  }

  function selectAllShown() {
    const set = new Set(selected());
    for (const h of shownHosts()) set.add(h.id);
    const next = Array.from(set);
    setSelected(next);
    syncTargetVar(next);
  }

  function clearShown() {
    const drop = new Set(shownHosts().map((h) => h.id));
    const next = selected().filter((id) => !drop.has(id));
    setSelected(next);
    syncTargetVar(next);
  }

  async function handleExecute() {
    const item = props.item;
    if (!item || submitting()) return;
    setSubmitting(true);
    try {
      const sel = selected();
      const payload = {
        item_id: item.id,
        variables: vars(),
      };
      if (sel.length === 1) {
        payload.host_id = sel[0];
      }
      if (isCmdModified()) {
        payload.command_override = tempCmd();
      }
      await executionsApi.start(payload);
      toast.info(`Started: ${item.name}`);
      if (typeof props.onStarted === 'function') {
        props.onStarted(item.id);
      }
      if (typeof props.onClose === 'function') {
        props.onClose();
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to start execution');
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Modal
      open={Boolean(props.open && props.item)}
      onClose={() => {
        if (!submitting() && props.onClose) props.onClose();
      }}
      title="Execute Task"
      width="lg"
      footer={
        <>
          <button
            type="button"
            class="btn btn-sm"
            disabled={submitting()}
            onClick={() => props.onClose && props.onClose()}
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            disabled={submitting() || !props.item}
            onClick={handleExecute}
          >
            <Show when={submitting()} fallback={<Play class="h-3.5 w-3.5" />}>
              <Loader2 class="h-3.5 w-3.5 animate-spin" />
            </Show>
            <span>Execute</span>
          </button>
        </>
      }
    >
      <Show when={props.item}>
        {(item) => (
          <div class="flex flex-col gap-3">
            <div>
              <div class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                {item().name}
              </div>
              <Show when={item().description}>
                <div class="mt-0.5 text-xs" style={{ color: 'var(--text-muted)' }}>
                  {item().description}
                </div>
              </Show>
            </div>

            {/* Command Box */}
            <div
              class="rounded border p-2.5"
              style={{ 'border-color': 'var(--border)', 'background-color': 'var(--bg)' }}
            >
              <div class="mb-1.5 flex items-center justify-between gap-2">
                <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                  Command:
                </span>
                <Show when={!editingCmd()}>
                  <button
                    type="button"
                    class="btn btn-sm py-0.5 text-[11px]"
                    onClick={() => {
                      if (!isCmdModified()) setTempCmd(item().command_template || '');
                      setEditingCmd(true);
                    }}
                  >
                    <Pencil class="h-3 w-3" />
                    <span>Edit</span>
                  </button>
                </Show>
              </div>
              <Show
                when={editingCmd()}
                fallback={
                  <pre
                    class="overflow-x-auto whitespace-pre-wrap break-all font-mono text-xs"
                    style={{ color: isCmdModified() ? 'var(--warning)' : 'var(--accent)' }}
                    title={isCmdModified() ? 'Modified from template' : undefined}
                  >
                    {isCmdModified() ? `${tempCmd()} *` : item().command_template}
                  </pre>
                }
              >
                <div class="flex flex-col gap-2">
                  <textarea
                    class="input font-mono text-xs"
                    rows={3}
                    value={tempCmd()}
                    onInput={(e) => setTempCmd(e.currentTarget.value)}
                  />
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="btn btn-sm"
                      onClick={() => {
                        setTempCmd(item().command_template || '');
                        setEditingCmd(false);
                      }}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      class="btn btn-primary btn-sm"
                      onClick={() => setEditingCmd(false)}
                    >
                      Done
                    </button>
                  </div>
                </div>
              </Show>
            </div>

            {/* Variable Inputs */}
            <Show when={itemVarEntries().length > 0}>
              <div class="rounded border" style={{ 'border-color': 'var(--border)' }}>
                <button
                  type="button"
                  class="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-xs font-medium hover:bg-[var(--surface-2)]"
                  style={{ color: 'var(--text)' }}
                  onClick={() => setVarsOpen((o) => !o)}
                >
                  <Show when={varsOpen()} fallback={<ChevronRight class="h-3.5 w-3.5" />}>
                    <ChevronDown class="h-3.5 w-3.5" />
                  </Show>
                  <span>Variables ({itemVarEntries().length})</span>
                </button>
                <Show when={varsOpen()}>
                  <div
                    class="flex flex-col gap-2 border-t p-2.5"
                    style={{ 'border-color': 'var(--border)' }}
                  >
                    <For each={itemVarEntries()}>
                      {([key, defaultVal]) => {
                        const placeholder = () =>
                          defaultVal && typeof defaultVal === 'object' && !Array.isArray(defaultVal)
                            ? '[object Object]'
                            : varText(defaultVal);
                        return (
                          <label class="flex flex-col gap-0.5 text-xs">
                            <span class="font-mono" style={{ color: 'var(--text-muted)' }}>
                              {key}
                            </span>
                            <input
                              type="text"
                              class="input font-mono text-xs"
                              placeholder={placeholder()}
                              value={varText(vars()[key])}
                              onInput={(e) => {
                                const val = e.currentTarget.value;
                                setVars((prev) => ({ ...prev, [key]: val }));
                              }}
                            />
                          </label>
                        );
                      }}
                    </For>
                  </div>
                </Show>
              </div>
            </Show>

            {/* Target by Tags + Host Picker */}
            <Show when={hostsLoading() || hosts().length > 0}>
              <div class="flex flex-col gap-1.5">
                <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                  Target by tags (hosts matching any selected tag)
                </span>
                <div
                  class="max-h-24 overflow-y-auto rounded border p-2"
                  style={{ 'border-color': 'var(--border)', 'background-color': 'var(--bg)' }}
                >
                  <Show
                    when={allTags().length > 0}
                    fallback={
                      <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                        {hostsLoading()
                          ? 'Loading tags...'
                          : 'No tags on hosts yet (run discovery first)'}
                      </span>
                    }
                  >
                    <div class="flex flex-wrap gap-2">
                      <For each={allTags()}>
                        {(tag) => (
                          <label class="flex cursor-pointer items-center gap-1.5 text-xs">
                            <input
                              type="checkbox"
                              checked={selectedTags().includes(tag)}
                              onChange={() => toggleTag(tag)}
                            />
                            <span>{tag}</span>
                          </label>
                        )}
                      </For>
                    </div>
                  </Show>
                </div>
                <span class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                  {tagHintText()}
                </span>
              </div>

              <div class="flex flex-col gap-1.5">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                    Target Hosts ({filteredByTagAndDomain().length})
                  </span>
                  <Show when={allDomains().length > 0}>
                    <select
                      class="input w-auto py-1 text-xs"
                      value={domainFilter()}
                      onChange={(e) => setDomainFilter(e.currentTarget.value)}
                    >
                      <option value="">Domain: All</option>
                      <For each={allDomains()}>
                        {(d) => <option value={d}>{d}</option>}
                      </For>
                    </select>
                  </Show>
                </div>

                <div class="flex items-center gap-1.5">
                  <div class="relative flex-1">
                    <Search
                      class="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2"
                      style={{ color: 'var(--text-muted)' }}
                    />
                    <input
                      type="text"
                      class="input pl-8 py-1 text-xs"
                      placeholder="Search targets..."
                      value={search()}
                      onInput={(e) => setSearch(e.currentTarget.value)}
                    />
                  </div>
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={shownHosts().length === 0}
                    onClick={selectAllShown}
                  >
                    Select All
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={shownHosts().length === 0}
                    onClick={clearShown}
                  >
                    Clear
                  </button>
                </div>

                <div
                  class="max-h-44 overflow-y-auto rounded border p-1.5"
                  style={{ 'border-color': 'var(--border)', 'background-color': 'var(--bg)' }}
                >
                  <Show
                    when={!hostsLoading()}
                    fallback={
                      <div
                        class="flex items-center gap-2 p-2 text-xs"
                        style={{ color: 'var(--text-muted)' }}
                      >
                        <Loader2 class="h-3.5 w-3.5 animate-spin" />
                        <span>Loading hosts...</span>
                      </div>
                    }
                  >
                    <Show
                      when={shownHosts().length > 0}
                      fallback={
                        <div class="p-2 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                          No matching targets found
                        </div>
                      }
                    >
                      <div class="flex flex-col gap-0.5">
                        <For each={shownHosts()}>
                          {(h) => {
                            const dom = () => hostDomain(h);
                            const label = () =>
                              h.ip_address ? `${hostDisplay(h)} (${h.ip_address})` : hostDisplay(h);
                            return (
                              <label class="flex cursor-pointer items-center justify-between gap-2 rounded px-1.5 py-1 text-xs hover:bg-[var(--surface-2)]">
                                <span class="flex min-w-0 items-center gap-2">
                                  <input
                                    type="checkbox"
                                    checked={selectedSet().has(h.id)}
                                    onChange={() => toggleHost(h.id)}
                                  />
                                  <span class="truncate font-mono">{label()}</span>
                                </span>
                                <Show when={dom()}>
                                  <span
                                    class="shrink-0 rounded px-1.5 py-0 text-[10px]"
                                    style={{
                                      color: 'var(--purple)',
                                      'background-color': 'rgba(168, 85, 247, 0.14)',
                                    }}
                                  >
                                    {dom()}
                                  </span>
                                </Show>
                              </label>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </Show>
                </div>

                <div class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                  <Show
                    when={shownHosts().length !== hosts().length && (selectedTags().length > 0 || domainFilter())}
                  >
                    <span>Showing only hosts matching selected filter(s). </span>
                  </Show>
                  <span>
                    Selected targets injected into{' '}
                    <code class="font-mono">{targetKey()}</code>
                    {selected().length === 1 ? ' (host_id linked).' : '.'}
                  </span>
                </div>
              </div>
            </Show>
          </div>
        )}
      </Show>
    </Modal>
  );
}

// ------------------------------------------------------------ ProjectScreen

export function ProjectScreen() {
  const live = useLive();

  const projectId = createMemo(() => {
    const id = nav().params?.id;
    return typeof id === 'number' && Number.isFinite(id) ? id : Number(id);
  });

  const [summary, setSummary] = createSignal(null);
  const [groups, setGroups] = createSignal([]);
  const [flows, setFlows] = createSignal([]);
  const [domains, setDomains] = createSignal([]);
  const [loading, setLoading] = createSignal(true);
  const [failed, setFailed] = createSignal(false);

  const [tab, setTab] = createSignal('checklist');
  const [adOpen, setAdOpen] = createSignal(false);

  // Inline title rename
  const [editingTitle, setEditingTitle] = createSignal(false);
  const [titleDraft, setTitleDraft] = createSignal('');
  let titleInputRef = null;
  let cancelTitleEdit = false;

  // Checklist state
  const [query, setQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const [collapsed, setCollapsed] = createSignal(new Set());
  const [selectedIds, setSelectedIds] = createSignal([]);
  const [scanning, setScanning] = createSignal(false);
  const [pendingScrollGroupId, setPendingScrollGroupId] = createSignal(null);

  // Modals (never clobbered by background WS reloads)
  const [execItem, setExecItem] = createSignal(null);
  const [outModal, setOutModal] = createSignal(null); // { execId, title }
  const [deleteDlg, setDeleteDlg] = createSignal(null); // { isGroup, id, name }
  const [bulkKind, setBulkKind] = createSignal(null); // 'checklist' | 'flows' | null
  const [flowRunTarget, setFlowRunTarget] = createSignal(null);
  const [flowDeleteTarget, setFlowDeleteTarget] = createSignal(null); // { id, name }

  // Import templates modal
  const [importState, setImportState] = createSignal(null); // { kind: 'checklist'|'flows', templates, loading, selected, domainId, importing }

  const groupRefs = new Map();
  let lastPid = null;
  let loadSeq = 0;
  let flowsSeq = 0;

  async function loadFlowsOnly(pid) {
    if (!Number.isFinite(pid)) return;
    const seq = ++flowsSeq;
    try {
      const res = await flowsApi.list(pid);
      if (seq !== flowsSeq) return;
      setFlows(Array.isArray(res) ? res : []);
    } catch (err) {
      if (seq !== flowsSeq) return;
      toast.error(err?.message || 'Failed to load flows');
    }
  }

  async function loadAll(pid, opts = {}) {
    if (!Number.isFinite(pid)) {
      setFailed(true);
      setLoading(false);
      return;
    }
    const seq = ++loadSeq;
    if (!opts.silent) {
      setLoading(true);
      setFailed(false);
    }
    try {
      const [projRes, groupsRes, flowsRes, adRes] = await Promise.all([
        projectsApi.get(pid),
        checklistsApi.listGroups(pid),
        flowsApi.list(pid),
        adDomainsApi.list(pid).catch(() => ({ domains: [] })),
      ]);
      if (seq !== loadSeq) return;
      setSummary(projRes?.summary || null);
      const nextGroups = Array.isArray(groupsRes) ? groupsRes : [];
      setGroups(nextGroups);
      setFlows(Array.isArray(flowsRes) ? flowsRes : []);
      const adEntries = Array.isArray(adRes?.domains) ? adRes.domains : [];
      setDomains(adEntries.map((e) => (e && e.domain ? e.domain : e)).filter((d) => d && d.id != null));
      setFailed(false);

      // Prune deleted items from multi-select
      const validItemIds = new Set();
      for (const g of nextGroups) {
        for (const v of g.items || []) {
          if (v?.item?.id != null) validItemIds.add(v.item.id);
        }
      }
      setSelectedIds((prev) => prev.filter((id) => validItemIds.has(id)));
    } catch (err) {
      if (seq !== loadSeq) return;
      if (!opts.silent && !summary()) {
        setFailed(true);
      }
      toast.error(err?.message || 'Failed to load project');
    } finally {
      if (seq === loadSeq && !opts.silent) {
        setLoading(false);
      }
    }
  }

  // Initial load + reset on projectId change (consume one-shot openTab hint).
  createEffect(() => {
    const pid = projectId();
    if (pid !== lastPid) {
      lastPid = pid;
      setSummary(null);
      setGroups([]);
      setFlows([]);
      setDomains([]);
      setEditingTitle(false);
      setQuery('');
      setStatusFilter('all');
      setCollapsed(new Set());
      setSelectedIds([]);
      setExecItem(null);
      setOutModal(null);
      setDeleteDlg(null);
      setBulkKind(null);
      setFlowRunTarget(null);
      setFlowDeleteTarget(null);
      setImportState(null);
      setAdOpen(false);
      setPendingScrollGroupId(null);

      const hint = validTab(consumeOpenTab());
      setTab(hint || 'checklist');
      loadAll(pid);
    }
  });

  // Reactive reload on live WS generation bumps (without clobbering open modals!).
  let prevGen = live.generation();
  createEffect(() => {
    const gen = live.generation();
    if (gen === prevGen) return;
    prevGen = gen;
    const pid = projectId();
    if (Number.isFinite(pid)) {
      loadAll(pid, { silent: true });
    }
  });

  // Also consume openTab if navigated onto same project with a hint.
  createEffect(() => {
    nav();
    const hint = validTab(consumeOpenTab());
    if (hint) {
      setTab(hint);
      if (hint === 'flows' && Number.isFinite(projectId())) {
        loadFlowsOnly(projectId());
      }
    }
  });

  // Scroll to newly generated or clicked checklist group once rendered.
  createEffect(() => {
    const gid = pendingScrollGroupId();
    const activeTab = tab();
    groups();
    if (gid == null || activeTab !== 'checklist') return;
    const el = groupRefs.get(gid);
    if (el) {
      requestAnimationFrame(() => {
        el.scrollIntoView({ behavior: 'smooth', block: 'start' });
      });
      setPendingScrollGroupId(null);
    }
  });

  const project = createMemo(() => summary()?.project || null);
  const overallProgress = createMemo(() => Math.round(Number(summary()?.progress || 0)));
  const hostCount = createMemo(() => Number(summary()?.host_count || 0));

  const queryWords = createMemo(() =>
    query()
      .split(/\s+/)
      .map((w) => w.trim().toLowerCase())
      .filter((w) => w.length > 0)
  );

  const isFiltering = createMemo(() => queryWords().length > 0 || statusFilter() !== 'all');

  const batchByItemId = createMemo(() => {
    const map = new Map();
    for (const g of groups()) {
      const bp = g.batch_progress;
      if (bp && typeof bp === 'object') {
        for (const [k, v] of Object.entries(bp)) {
          map.set(Number(k), v);
        }
      }
    }
    return map;
  });

  const filteredGroups = createMemo(() => {
    const words = queryWords();
    const sf = statusFilter();
    const filtering = words.length > 0 || sf !== 'all';
    const out = [];
    for (const g of groups()) {
      const gName = g.group?.name || '';
      const matchedItems = (g.items || []).filter((v) => itemMatchesFilter(gName, v, words, sf));
      if (filtering && matchedItems.length === 0) continue;
      out.push({ entry: g, items: matchedItems });
    }
    return out;
  });

  const selectedSet = createMemo(() => new Set(selectedIds()));

  // Inline rename handlers
  function startTitleEdit() {
    const p = project();
    if (!p) return;
    cancelTitleEdit = false;
    setTitleDraft(p.name || '');
    setEditingTitle(true);
    requestAnimationFrame(() => {
      if (titleInputRef) {
        titleInputRef.focus();
        titleInputRef.select();
      }
    });
  }

  async function commitTitleEdit() {
    if (cancelTitleEdit) {
      cancelTitleEdit = false;
      setEditingTitle(false);
      return;
    }
    if (!editingTitle()) return;
    setEditingTitle(false);
    const p = project();
    const next = titleDraft().trim();
    if (!p || !next || next === p.name) return;
    try {
      const res = await projectsApi.update(projectId(), { name: next });
      if (res?.summary) setSummary(res.summary);
      toast.info('Project renamed');
    } catch (err) {
      toast.error(err?.message || 'Failed to rename project');
    }
  }

  function handleTabClick(nextTab) {
    setTab(nextTab);
    if (nextTab === 'flows') {
      loadFlowsOnly(projectId());
    }
  }

  async function handleGenerateServiceScans() {
    if (scanning()) return;
    setTab('checklist');
    setScanning(true);
    try {
      const res = await projectsApi.scriptScan(projectId(), {});
      const createdCount = Array.isArray(res?.item_ids) ? res.item_ids.length : 0;
      const skippedCount = Array.isArray(res?.skipped) ? res.skipped.length : 0;
      const skippedNote = skippedCount > 0 ? ` (${skippedCount} services skipped)` : '';
      toast.info(`Created ${createdCount} Service Scan items${skippedNote}`);
      await loadAll(projectId(), { silent: true });
      if (res?.group_id) {
        setCollapsed((prev) => {
          const next = new Set(prev);
          next.delete(res.group_id);
          return next;
        });
        setPendingScrollGroupId(res.group_id);
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to generate service scans');
    } finally {
      setScanning(false);
    }
  }

  function toggleGroupCollapsed(groupId) {
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }

  function goToGroup(groupId) {
    setCollapsed((prev) => {
      const next = new Set(prev);
      next.delete(groupId);
      return next;
    });
    const entry = groups().find((g) => g.group?.id === groupId);
    if (entry && isFiltering()) {
      const hasVisible = (entry.items || []).some((v) =>
        itemMatchesFilter(entry.group?.name || '', v, queryWords(), statusFilter())
      );
      if (!hasVisible) {
        setQuery('');
        setStatusFilter('all');
      }
    }
    setPendingScrollGroupId(groupId);
  }

  function toggleSelectItem(itemId) {
    setSelectedIds((prev) =>
      prev.includes(itemId) ? prev.filter((id) => id !== itemId) : [...prev, itemId]
    );
  }

  async function handleQuickRun(item) {
    try {
      const vars =
        item.variables && typeof item.variables === 'object' && !Array.isArray(item.variables)
          ? item.variables
          : {};
      await executionsApi.start({ item_id: item.id, variables: vars });
      toast.info(`Started: ${item.name}`);
      setSelectedIds((prev) => prev.filter((id) => id !== item.id));
    } catch (err) {
      toast.error(err?.message || 'Failed to start execution');
    }
  }

  async function handleRunAll() {
    const ids = selectedIds();
    if (ids.length === 0) return;
    setSelectedIds([]);
    try {
      const res = await executionsApi.bulkStart(ids);
      const started = Array.isArray(res?.started) ? res.started.length : 0;
      const errs = Array.isArray(res?.errors) ? res.errors : [];
      if (errs.length > 0) {
        toast.error(`Started ${started} task${started === 1 ? '' : 's'}, ${errs.length} failed`);
      } else {
        toast.info(`Started ${started || ids.length} task${(started || ids.length) === 1 ? '' : 's'}`);
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to start bulk execution');
    }
  }

  function handleViewOutput(itemView) {
    if (!itemView.last_execution_id) {
      toast.error('No execution record found');
      return;
    }
    setOutModal({
      execId: itemView.last_execution_id,
      title: `Output: ${itemView.item?.name || ''}`,
    });
  }

  async function handleStop(itemView, batch) {
    const batchRun = isBatchRunning(batch);
    const execId = batchRun ? batch.execution_id : itemView.last_execution_id;
    if (!execId) return;
    try {
      if (batchRun) {
        await executionsApi.cancelBatch(execId);
        toast.info('Batch execution killed');
      } else {
        await executionsApi.cancel(execId);
        toast.info('Execution stopped');
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to stop execution');
    }
  }

  async function handleConfirmDeleteDlg(hard) {
    const dlg = deleteDlg();
    if (!dlg) return;
    try {
      if (dlg.isGroup) {
        await checklistsApi.deleteGroup(dlg.id, hard);
        toast.info('Group deleted');
      } else {
        await checklistsApi.deleteItem(dlg.id, hard);
        toast.info('Item deleted');
        setSelectedIds((prev) => prev.filter((id) => id !== dlg.id));
      }
      setDeleteDlg(null);
      await loadAll(projectId(), { silent: true });
    } catch (err) {
      toast.error(err?.message || 'Failed to delete');
    }
  }

  async function handleConfirmFlowDelete() {
    const target = flowDeleteTarget();
    setFlowDeleteTarget(null);
    if (!target) return;
    try {
      await flowsApi.delete(target.id);
      toast.info('Flow deleted');
      await loadFlowsOnly(projectId());
    } catch (err) {
      toast.error(err?.message || 'Failed to delete flow');
    }
  }

  // Import Templates Modal
  async function openImportModal(kind) {
    setImportState({
      kind,
      templates: [],
      loading: true,
      selected: [],
      domainId: '',
      importing: false,
    });
    try {
      if (kind === 'flows') {
        const list = await flowsApi.list();
        const templates = (Array.isArray(list) ? list : [])
          .filter((e) => e?.flow?.is_template)
          .map((e) => ({
            id: e.flow.id,
            name: e.flow.name,
            description: e.flow.description || '',
            meta: `${e.step_count ?? 0} step${e.step_count === 1 ? '' : 's'}`,
          }));
        setImportState((prev) => (prev && prev.kind === kind ? { ...prev, templates, loading: false } : prev));
      } else {
        const list = await checklistsApi.listGroups();
        const templates = (Array.isArray(list) ? list : [])
          .filter((e) => e?.group?.is_template && !e?.group?.is_trashed)
          .map((e) => ({
            id: e.group.id,
            name: e.group.name,
            description: e.group.description || '',
            meta: `${(e.items || []).length} item${(e.items || []).length === 1 ? '' : 's'}`,
          }));
        setImportState((prev) => (prev && prev.kind === kind ? { ...prev, templates, loading: false } : prev));
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to load templates');
      setImportState(null);
    }
  }

  function toggleImportTemplate(id) {
    setImportState((prev) => {
      if (!prev) return prev;
      const sel = prev.selected.includes(id)
        ? prev.selected.filter((x) => x !== id)
        : [...prev.selected, id];
      return { ...prev, selected: sel };
    });
  }

  async function submitImportTemplates() {
    const st = importState();
    if (!st || st.selected.length === 0 || st.importing) return;
    setImportState({ ...st, importing: true });
    try {
      const domainId = st.domainId === '' ? undefined : Number(st.domainId);
      if (st.kind === 'flows') {
        await flowsApi.importTemplates(projectId(), st.selected, domainId);
      } else {
        await checklistsApi.importTemplates(projectId(), st.selected, domainId);
      }
      toast.info(`Imported ${st.selected.length} template${st.selected.length === 1 ? '' : 's'}`);
      setImportState(null);
      await loadAll(projectId(), { silent: true });
    } catch (err) {
      toast.error(err?.message || 'Failed to import templates');
      setImportState((prev) => (prev ? { ...prev, importing: false } : prev));
    }
  }

  const bulkRows = createMemo(() => {
    const kind = bulkKind();
    if (kind === 'flows') {
      return flows().map((entry) => ({
        id: entry.flow.id,
        label: entry.flow.name,
        subtitle: `${entry.step_count ?? 0} steps`,
      }));
    }
    if (kind === 'checklist') {
      return groups().map((g) => ({
        id: g.group.id,
        label: g.group.name,
        subtitle: `${(g.items || []).length} items`,
        children: (g.items || []).map((v) => ({
          id: v.item.id,
          label: v.item.name,
        })),
      }));
    }
    return [];
  });

  async function handleBulkDelete(parentIds, childIds) {
    const kind = bulkKind();
    if (kind === 'flows') {
      const res = await flowsApi.bulkDelete(parentIds);
      await loadFlowsOnly(projectId());
      return res;
    }
    let failedCount = 0;
    if (parentIds.length > 0) {
      try {
        await checklistsApi.bulkDeleteGroups(parentIds, false);
      } catch {
        failedCount += parentIds.length;
      }
    }
    if (childIds.length > 0) {
      try {
        await checklistsApi.bulkDeleteItems(childIds, false);
      } catch {
        failedCount += childIds.length;
      }
    }
    await loadAll(projectId(), { silent: true });
    return { failed: failedCount };
  }

  onCleanup(() => {
    groupRefs.clear();
  });

  const tabClass = (active) =>
    `px-3 py-1.5 text-xs font-medium border-b-2 transition-colors cursor-pointer whitespace-nowrap ${
      active
        ? 'border-[var(--accent)] text-[var(--accent)]'
        : 'border-transparent text-[var(--text-muted)] hover:text-[var(--text)]'
    }`;

  return (
    <div class="flex h-full min-h-0 flex-col gap-3">
      <Show
        when={!loading() || project()}
        fallback={
          <div class="card flex items-center gap-2 p-6 text-sm" style={{ color: 'var(--text-muted)' }}>
            <Loader2 class="h-4 w-4 animate-spin" />
            <span>Loading project...</span>
          </div>
        }
      >
        <Show
          when={project()}
          fallback={
            <div class="card flex flex-col items-start gap-3 p-6">
              <button type="button" class="btn btn-sm" onClick={() => navigate('/')}>
                <ArrowLeft class="h-3.5 w-3.5" />
                <span>Dashboard</span>
              </button>
              <p class="text-sm" style={{ color: failed() ? 'var(--danger)' : 'var(--text-muted)' }}>
                {failed() ? 'Project not found.' : 'No project data available.'}
              </p>
            </div>
          }
        >
          {(proj) => (
            <>
              {/* Top Bar */}
              <div class="card flex flex-col gap-2 px-3 py-2.5">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex min-w-0 flex-1 items-center gap-2.5">
                    <button
                      type="button"
                      class="btn btn-sm shrink-0"
                      onClick={() => navigate('/')}
                    >
                      <ArrowLeft class="h-3.5 w-3.5" />
                      <span>Dashboard</span>
                    </button>

                    <div class="min-w-0 flex-1">
                      <Show
                        when={editingTitle()}
                        fallback={
                          <div class="flex flex-wrap items-center gap-2">
                            <button
                              type="button"
                              class="truncate text-left text-base font-semibold hover:underline"
                              style={{ color: 'var(--text)' }}
                              title="Click to rename"
                              onClick={startTitleEdit}
                            >
                              {proj().name}
                            </button>
                            <StatusBadge status={proj().status} size="xs" />
                          </div>
                        }
                      >
                        <input
                          ref={(el) => {
                            titleInputRef = el;
                          }}
                          type="text"
                          maxlength={255}
                          class="input w-full max-w-md py-0.5 text-base font-semibold"
                          value={titleDraft()}
                          onInput={(e) => setTitleDraft(e.currentTarget.value)}
                          onBlur={commitTitleEdit}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter') {
                              e.preventDefault();
                              e.currentTarget.blur();
                            } else if (e.key === 'Escape') {
                              e.preventDefault();
                              e.stopPropagation();
                              cancelTitleEdit = true;
                              e.currentTarget.blur();
                            }
                          }}
                        />
                      </Show>
                      <Show when={proj().description}>
                        <div class="truncate text-xs" style={{ color: 'var(--text-muted)' }}>
                          {proj().description}
                        </div>
                      </Show>
                    </div>
                  </div>

                  <div class="flex shrink-0 flex-wrap items-center gap-3">
                    <div
                      class="flex items-center gap-3 text-xs tabular-nums"
                      style={{ color: 'var(--text-muted)' }}
                    >
                      <span>
                        <strong style={{ color: 'var(--text)' }}>{hostCount()}</strong>{' '}
                        {hostCount() === 1 ? 'host' : 'hosts'}
                      </span>
                      <span>
                        <strong style={{ color: 'var(--text)' }}>{overallProgress()}%</strong> done
                      </span>
                    </div>
                    <button
                      type="button"
                      class="btn btn-primary btn-sm"
                      disabled={scanning()}
                      title="Create NSE script scan items per service type (targets from host tags)"
                      onClick={handleGenerateServiceScans}
                    >
                      <Show when={scanning()} fallback={<Radar class="h-3.5 w-3.5" />}>
                        <Loader2 class="h-3.5 w-3.5 animate-spin" />
                      </Show>
                      <span>Generate Service Scans</span>
                    </button>
                  </div>
                </div>
              </div>

              {/* Collapsible AD Domains Section */}
              <div class="card overflow-hidden">
                <button
                  type="button"
                  class="flex w-full items-center justify-between px-3 py-1.5 text-left text-xs font-medium hover:bg-[var(--surface-2)]"
                  style={{ color: 'var(--text)' }}
                  onClick={() => setAdOpen((o) => !o)}
                >
                  <span class="flex items-center gap-1.5">
                    <Show when={adOpen()} fallback={<ChevronRight class="h-3.5 w-3.5" />}>
                      <ChevronDown class="h-3.5 w-3.5" />
                    </Show>
                    <span>AD Domains</span>
                    <span class="tabular-nums" style={{ color: 'var(--text-muted)' }}>
                      ({domains().length})
                    </span>
                  </span>
                  <span class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                    {adOpen() ? 'Hide' : 'Manage domains & DNS'}
                  </span>
                </button>
                <Show when={adOpen()}>
                  <div
                    class="border-t p-3"
                    style={{ 'border-color': 'var(--border)' }}
                  >
                    <AdDomainsPanel projectId={projectId()} />
                  </div>
                </Show>
              </div>

              {/* 4 Tabs */}
              <div
                class="flex shrink-0 items-center gap-1 overflow-x-auto border-b"
                style={{ 'border-color': 'var(--border)' }}
                role="tablist"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === 'checklist'}
                  class={tabClass(tab() === 'checklist')}
                  onClick={() => handleTabClick('checklist')}
                >
                  Checklist
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === 'flows'}
                  class={tabClass(tab() === 'flows')}
                  onClick={() => handleTabClick('flows')}
                >
                  Flows
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === 'assets'}
                  class={tabClass(tab() === 'assets')}
                  onClick={() => handleTabClick('assets')}
                >
                  Assets
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === 'variables'}
                  class={tabClass(tab() === 'variables')}
                  onClick={() => handleTabClick('variables')}
                >
                  Variables
                </button>
              </div>

              {/* Tab Body */}
              <div class="min-h-0 flex-1 overflow-y-auto">
                {/* ---------------- CHECKLIST TAB ---------------- */}
                <Show when={tab() === 'checklist'}>
                  <div class="grid grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_272px]">
                    {/* Left: Toolbar & Groups */}
                    <div class="flex min-w-0 flex-col gap-3">
                      {/* Multi-select Bulk Bar */}
                      <Show when={selectedIds().length > 0}>
                        <div
                          class="flex flex-wrap items-center justify-between gap-2 rounded border px-3 py-2 text-xs"
                          style={{
                            'border-color': 'var(--accent)',
                            'background-color': 'rgba(59, 130, 246, 0.14)',
                          }}
                        >
                          <span class="font-semibold tabular-nums" style={{ color: 'var(--text)' }}>
                            {selectedIds().length} selected
                          </span>
                          <div class="flex items-center gap-1.5">
                            <button
                              type="button"
                              class="btn btn-sm"
                              onClick={() => setSelectedIds([])}
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              class="btn btn-primary btn-sm"
                              onClick={handleRunAll}
                            >
                              <Play class="h-3.5 w-3.5" />
                              <span>Run All</span>
                            </button>
                          </div>
                        </div>
                      </Show>

                      {/* Toolbar */}
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex flex-1 flex-wrap items-center gap-1.5">
                          <div class="relative min-w-[200px] flex-1 max-w-sm">
                            <Search
                              class="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2"
                              style={{ color: 'var(--text-muted)' }}
                            />
                            <input
                              type="text"
                              class="input pl-8 py-1 text-xs"
                              placeholder="Search group, name, description, command..."
                              value={query()}
                              onInput={(e) => setQuery(e.currentTarget.value)}
                            />
                          </div>
                          <select
                            class="input w-auto py-1 text-xs"
                            value={statusFilter()}
                            onChange={(e) => setStatusFilter(e.currentTarget.value)}
                          >
                            <For each={STATUS_FILTERS}>
                              {(opt) => <option value={opt.value}>{opt.label}</option>}
                            </For>
                          </select>
                          <Show when={isFiltering()}>
                            <button
                              type="button"
                              class="btn btn-sm"
                              onClick={() => {
                                setQuery('');
                                setStatusFilter('all');
                              }}
                            >
                              <X class="h-3.5 w-3.5" />
                              <span>Clear</span>
                            </button>
                          </Show>
                        </div>

                        <div class="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            class="btn btn-sm"
                            onClick={() => openImportModal('checklist')}
                          >
                            <Download class="h-3.5 w-3.5" />
                            <span>Import Templates</span>
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            disabled={groups().length === 0}
                            onClick={() => setBulkKind('checklist')}
                          >
                            <Trash2 class="h-3.5 w-3.5" />
                            <span>Delete...</span>
                          </button>
                        </div>
                      </div>

                      {/* Empty State */}
                      <Show when={groups().length === 0}>
                        <div class="card py-10 text-center">
                          <div class="text-sm font-medium" style={{ color: 'var(--text)' }}>
                            No checklist groups yet
                          </div>
                          <div class="mt-1 text-xs" style={{ color: 'var(--text-muted)' }}>
                            Import templates from Library or generate service scans to get started.
                          </div>
                        </div>
                      </Show>

                      <Show when={groups().length > 0 && isFiltering() && filteredGroups().length === 0}>
                        <div class="card py-8 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                          No items match the filter.
                        </div>
                      </Show>

                      {/* Group Cards */}
                      <div class="flex flex-col gap-2.5">
                        <For each={filteredGroups()}>
                          {({ entry, items }) => {
                            const g = () => entry.group;
                            const stats = () => entry.stats || { total: 0, completed: 0, percentage: 0 };
                            const pct = () => Math.max(0, Math.min(100, Number(stats().percentage || 0)));
                            const expanded = () => isFiltering() || !collapsed().has(g().id);
                            const spd = () => speedBadge(g().speed_profile);

                            return (
                              <div
                                ref={(el) => {
                                  if (el) groupRefs.set(g().id, el);
                                  else groupRefs.delete(g().id);
                                }}
                                class="card overflow-hidden"
                              >
                                {/* Group Header */}
                                <div
                                  class="flex flex-wrap items-center justify-between gap-2 px-3 py-2"
                                  style={{ 'background-color': 'var(--surface-2)' }}
                                >
                                  <div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
                                    <button
                                      type="button"
                                      class="flex min-w-0 items-center gap-1.5 text-left text-sm font-semibold hover:underline"
                                      style={{ color: 'var(--text)' }}
                                      onClick={() => toggleGroupCollapsed(g().id)}
                                    >
                                      <Show
                                        when={expanded()}
                                        fallback={<ChevronRight class="h-4 w-4 shrink-0" />}
                                      >
                                        <ChevronDown class="h-4 w-4 shrink-0" />
                                      </Show>
                                      <span class="truncate">{g().name}</span>
                                    </button>
                                    <Show when={entry.ad_domain_name}>
                                      <span
                                        class="rounded border px-1.5 py-0 text-[10px] font-medium"
                                        style={{
                                          color: 'var(--purple)',
                                          'background-color': 'rgba(168, 85, 247, 0.14)',
                                          'border-color': 'rgba(168, 85, 247, 0.4)',
                                        }}
                                      >
                                        {entry.ad_domain_name}
                                      </span>
                                    </Show>
                                    <Show when={spd()}>
                                      {(badge) => (
                                        <span
                                          class="rounded border px-1.5 py-0 text-[10px] font-medium"
                                          style={badge().style}
                                        >
                                          {badge().label}
                                        </span>
                                      )}
                                    </Show>
                                  </div>

                                  <div class="flex shrink-0 items-center gap-2">
                                    <span
                                      class="rounded border px-1.5 py-0 font-mono text-[10px] font-medium tabular-nums"
                                      style={{
                                        color: 'var(--accent)',
                                        'background-color': 'rgba(59, 130, 246, 0.14)',
                                        'border-color': 'rgba(59, 130, 246, 0.4)',
                                      }}
                                    >
                                      {stats().completed}/{stats().total}
                                    </span>
                                    <div
                                      class="h-1.5 w-20 overflow-hidden rounded-full"
                                      style={{ 'background-color': 'var(--border)' }}
                                      title={`${Math.round(pct())}%`}
                                    >
                                      <div
                                        class="h-full"
                                        style={{
                                          width: `${pct()}%`,
                                          'background-color': 'var(--accent)',
                                        }}
                                      />
                                    </div>
                                    <button
                                      type="button"
                                      class="btn btn-sm py-0.5 text-[11px]"
                                      style={{ color: 'var(--danger)' }}
                                      title="Delete Group"
                                      onClick={() =>
                                        setDeleteDlg({
                                          isGroup: true,
                                          id: g().id,
                                          name: g().name,
                                        })
                                      }
                                    >
                                      <Trash2 class="h-3 w-3" />
                                      <span>Delete</span>
                                    </button>
                                  </div>
                                </div>

                                {/* Items */}
                                <Show when={expanded()}>
                                  <div
                                    class="flex flex-col divide-y border-t"
                                    style={{ 'border-color': 'var(--border)' }}
                                  >
                                    <Show
                                      when={items.length > 0}
                                      fallback={
                                        <div
                                          class="px-3 py-3 text-xs"
                                          style={{ color: 'var(--text-muted)' }}
                                        >
                                          No items in this group.
                                        </div>
                                      }
                                    >
                                      <For each={items}>
                                        {(itemView) => {
                                          const item = () => itemView.item;
                                          const batch = () => batchByItemId().get(item().id) || null;
                                          const active = () => {
                                            const s = String(itemView.last_status || '').toLowerCase();
                                            return isBatchRunning(batch()) || s === 'running' || s === 'pending';
                                          };
                                          const isSelected = () => selectedSet().has(item().id);
                                          const descFirstLine = () => {
                                            const d = item().description;
                                            if (!d) return '';
                                            return String(d).split(/\r?\n/)[0];
                                          };

                                          return (
                                            <div
                                              class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
                                              style={{
                                                'background-color': isSelected()
                                                  ? 'rgba(59, 130, 246, 0.1)'
                                                  : 'var(--surface)',
                                              }}
                                            >
                                              <div class="flex min-w-0 flex-1 items-start gap-2">
                                                <input
                                                  type="checkbox"
                                                  class="mt-0.5 shrink-0"
                                                  checked={isSelected()}
                                                  onChange={() => toggleSelectItem(item().id)}
                                                />
                                                <div class="mt-0.5 shrink-0" title={itemView.last_status || 'Not run yet'}>
                                                  {statusDot(itemView.last_status)}
                                                </div>
                                                <div class="min-w-0 flex-1">
                                                  <div class="flex flex-wrap items-center gap-1.5">
                                                    <span
                                                      class="truncate font-semibold"
                                                      style={{ color: 'var(--text)' }}
                                                    >
                                                      {item().name}
                                                    </span>
                                                    <Show when={itemView.last_status}>
                                                      <StatusBadge status={itemView.last_status} size="xs" />
                                                    </Show>
                                                  </div>
                                                  <Show when={descFirstLine()}>
                                                    <div
                                                      class="truncate text-[11px]"
                                                      style={{ color: 'var(--text-muted)' }}
                                                    >
                                                      {descFirstLine()}
                                                    </div>
                                                  </Show>
                                                </div>
                                              </div>

                                              <div class="flex shrink-0 flex-wrap items-center gap-1.5">
                                                <Show when={batch()}>
                                                  {(b) => (
                                                    <span
                                                      class="rounded-full border px-2 py-0 font-mono text-[10px] font-semibold tabular-nums"
                                                      style={batchToneStyle(b())}
                                                      title={`${b().successful} successful / ${b().completed} completed / ${b().total} total`}
                                                    >
                                                      {b().successful}/{b().completed}/{b().total}
                                                    </span>
                                                  )}
                                                </Show>

                                                <button
                                                  type="button"
                                                  class="btn btn-sm py-0.5 text-[11px]"
                                                  title="View output"
                                                  onClick={() => handleViewOutput(itemView)}
                                                >
                                                  <Terminal class="h-3 w-3" />
                                                  <span>Output</span>
                                                </button>

                                                <Show
                                                  when={active()}
                                                  fallback={
                                                    <>
                                                      <button
                                                        type="button"
                                                        class="btn btn-sm py-0.5 text-[11px]"
                                                        title="Quick Run"
                                                        onClick={() => handleQuickRun(item())}
                                                      >
                                                        <Play class="h-3 w-3" />
                                                        <span>Run</span>
                                                      </button>
                                                      <button
                                                        type="button"
                                                        class="btn btn-sm py-0.5 text-[11px]"
                                                        title="Configure & Run"
                                                        onClick={() => setExecItem(item())}
                                                      >
                                                        <Settings class="h-3 w-3" />
                                                        <span>Configure</span>
                                                      </button>
                                                      <button
                                                        type="button"
                                                        class="btn btn-sm py-0.5 text-[11px]"
                                                        style={{ color: 'var(--danger)' }}
                                                        title="Delete Item"
                                                        onClick={() =>
                                                          setDeleteDlg({
                                                            isGroup: false,
                                                            id: item().id,
                                                            name: item().name,
                                                          })
                                                        }
                                                      >
                                                        <Trash2 class="h-3 w-3" />
                                                        <span>Delete</span>
                                                      </button>
                                                    </>
                                                  }
                                                >
                                                  <button
                                                    type="button"
                                                    class="btn btn-danger btn-sm py-0.5 text-[11px]"
                                                    title={isBatchRunning(batch()) ? 'Kill All (Batch)' : 'Stop Execution'}
                                                    onClick={() => handleStop(itemView, batch())}
                                                  >
                                                    <Square class="h-3 w-3" />
                                                    <span>Stop</span>
                                                  </button>
                                                </Show>
                                              </div>
                                            </div>
                                          );
                                        }}
                                      </For>
                                    </Show>
                                  </div>
                                </Show>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    </div>

                    {/* Right: Progress Card */}
                    <div class="card flex h-fit flex-col gap-2.5 p-3 lg:sticky lg:top-0">
                      <div class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                        Progress
                      </div>
                      <div class="flex flex-col gap-1">
                        <div class="flex items-center justify-between text-xs">
                          <span style={{ color: 'var(--text-muted)' }}>Overall</span>
                          <span class="font-semibold tabular-nums" style={{ color: 'var(--text)' }}>
                            {overallProgress()}%
                          </span>
                        </div>
                        <div
                          class="h-2 w-full overflow-hidden rounded-full"
                          style={{ 'background-color': 'var(--border)' }}
                        >
                          <div
                            class="h-full"
                            style={{
                              width: `${Math.max(0, Math.min(100, overallProgress()))}%`,
                              'background-color': 'var(--accent)',
                            }}
                          />
                        </div>
                      </div>

                      <Show when={groups().length > 0}>
                        <div
                          class="flex max-h-96 flex-col gap-2 overflow-y-auto border-t pt-2"
                          style={{ 'border-color': 'var(--border)' }}
                        >
                          <For each={groups()}>
                            {(g) => {
                              const pct = () =>
                                Math.max(0, Math.min(100, Number(g.stats?.percentage || 0)));
                              return (
                                <button
                                  type="button"
                                  class="flex flex-col gap-1 rounded px-1.5 py-1 text-left hover:bg-[var(--surface-2)]"
                                  title="Go to this group"
                                  onClick={() => goToGroup(g.group.id)}
                                >
                                  <div class="flex items-center justify-between gap-2 text-[11px]">
                                    <span
                                      class="truncate"
                                      style={{ color: 'var(--text-muted)' }}
                                    >
                                      {g.group.name}
                                    </span>
                                    <span class="shrink-0 tabular-nums" style={{ color: 'var(--text)' }}>
                                      {Math.round(pct())}%
                                    </span>
                                  </div>
                                  <div
                                    class="h-1 w-full overflow-hidden rounded-full"
                                    style={{ 'background-color': 'var(--border)' }}
                                  >
                                    <div
                                      class="h-full"
                                      style={{
                                        width: `${pct()}%`,
                                        'background-color': 'var(--accent)',
                                      }}
                                    />
                                  </div>
                                </button>
                              );
                            }}
                          </For>
                        </div>
                      </Show>
                    </div>
                  </div>
                </Show>

                {/* ---------------- FLOWS TAB ---------------- */}
                <Show when={tab() === 'flows'}>
                  <div class="flex flex-col gap-3">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <h2 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                        Project Flows
                      </h2>
                      <div class="flex items-center gap-1.5">
                        <button
                          type="button"
                          class="btn btn-sm"
                          onClick={() => openImportModal('flows')}
                        >
                          <Download class="h-3.5 w-3.5" />
                          <span>Import Templates</span>
                        </button>
                        <button
                          type="button"
                          class="btn btn-sm"
                          disabled={flows().length === 0}
                          onClick={() => setBulkKind('flows')}
                        >
                          <Trash2 class="h-3.5 w-3.5" />
                          <span>Delete...</span>
                        </button>
                      </div>
                    </div>

                    <Show
                      when={flows().length > 0}
                      fallback={
                        <div class="card py-10 text-center">
                          <div class="text-sm font-medium" style={{ color: 'var(--text)' }}>
                            No flows in this project
                          </div>
                          <div class="mt-1 text-xs" style={{ color: 'var(--text-muted)' }}>
                            Import a flow template from Library to get started.
                          </div>
                        </div>
                      }
                    >
                      <div class="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
                        <For each={flows()}>
                          {(entry) => {
                            const f = () => entry.flow;
                            const latestRunId = () => entry.latest_run?.id || null;
                            return (
                              <div class="card flex flex-col gap-2.5 p-3">
                                <div class="min-w-0">
                                  <Show
                                    when={latestRunId()}
                                    fallback={
                                      <div
                                        class="truncate text-sm font-semibold"
                                        style={{ color: 'var(--text)' }}
                                      >
                                        {f().name}
                                      </div>
                                    }
                                  >
                                    <button
                                      type="button"
                                      class="truncate text-left text-sm font-semibold hover:underline"
                                      style={{ color: 'var(--text)' }}
                                      title="Open latest run"
                                      onClick={() => navigate(`/flow-run/${encodeURIComponent(latestRunId())}`)}
                                    >
                                      {f().name}
                                    </button>
                                  </Show>
                                  <p
                                    class="mt-0.5 line-clamp-2 text-xs"
                                    style={{ color: 'var(--text-muted)' }}
                                  >
                                    {f().description || 'No description'}
                                  </p>
                                </div>

                                <div
                                  class="flex flex-wrap items-center gap-2 border-t pt-2 text-[11px]"
                                  style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                                >
                                  <Show when={entry.ad_domain_name}>
                                    <span
                                      class="rounded border px-1.5 py-0 text-[10px] font-medium"
                                      style={{
                                        color: 'var(--purple)',
                                        'background-color': 'rgba(168, 85, 247, 0.14)',
                                        'border-color': 'rgba(168, 85, 247, 0.4)',
                                      }}
                                    >
                                      {entry.ad_domain_name}
                                    </span>
                                  </Show>
                                  <span>{entry.step_count ?? 0} steps</span>
                                  <span class="tabular-nums">
                                    Updated {datePart(f().updated_at)}
                                  </span>
                                </div>

                                <div class="flex flex-wrap items-center justify-between gap-1.5">
                                  <div class="flex flex-wrap items-center gap-1.5">
                                    <button
                                      type="button"
                                      class="btn btn-primary btn-sm"
                                      onClick={() => setFlowRunTarget(f())}
                                    >
                                      <Play class="h-3 w-3" />
                                      <span>Run</span>
                                    </button>
                                    <button
                                      type="button"
                                      class="btn btn-sm"
                                      disabled={!latestRunId()}
                                      title={latestRunId() ? 'Open the latest run' : 'No runs yet'}
                                      onClick={() =>
                                        latestRunId() &&
                                        navigate(`/flow-run/${encodeURIComponent(latestRunId())}`)
                                      }
                                    >
                                      <ExternalLink class="h-3 w-3" />
                                      <span>Open Latest Run</span>
                                    </button>
                                    <button
                                      type="button"
                                      class="btn btn-sm"
                                      onClick={() => navigate(`/library/flow/${f().id}`)}
                                    >
                                      <Pencil class="h-3 w-3" />
                                      <span>Edit</span>
                                    </button>
                                  </div>
                                  <button
                                    type="button"
                                    class="btn btn-sm"
                                    style={{ color: 'var(--danger)' }}
                                    title="Delete Flow"
                                    onClick={() => setFlowDeleteTarget({ id: f().id, name: f().name })}
                                  >
                                    <Trash2 class="h-3 w-3" />
                                    <span>Delete</span>
                                  </button>
                                </div>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </div>
                </Show>

                {/* ---------------- ASSETS TAB ---------------- */}
                <Show when={tab() === 'assets'}>
                  <AssetsPanel projectId={projectId()} domains={domains()} />
                </Show>

                {/* ---------------- VARIABLES TAB ---------------- */}
                <Show when={tab() === 'variables'}>
                  <VariablesPanel projectId={projectId()} domains={domains()} />
                </Show>
              </div>
            </>
          )}
        </Show>
      </Show>

      {/* Execute Task Modal */}
      <ExecuteModal
        open={execItem() !== null}
        item={execItem()}
        projectId={projectId()}
        onStarted={(itemId) => setSelectedIds((prev) => prev.filter((id) => id !== itemId))}
        onClose={() => setExecItem(null)}
      />

      {/* Output Viewer Modal */}
      <Modal
        open={outModal() !== null}
        onClose={() => setOutModal(null)}
        title={outModal()?.title || 'Output'}
        width="xl"
      >
        <Show when={outModal()}>
          {(m) => (
            <div class="h-[72vh] min-h-[360px]">
              <OutputViewer
                executionId={m().execId}
                onSelectExecution={(id) =>
                  setOutModal((prev) => (prev ? { ...prev, execId: id } : prev))
                }
                onDeleted={() => {
                  setOutModal(null);
                  loadAll(projectId(), { silent: true });
                }}
              />
            </div>
          )}
        </Show>
      </Modal>

      {/* Soft vs Hard Delete Dialog (Checklist Group / Item) */}
      <Modal
        open={deleteDlg() !== null}
        onClose={() => setDeleteDlg(null)}
        title={deleteDlg()?.isGroup ? 'Delete Group' : 'Delete Item'}
        width="sm"
        footer={
          <>
            <button type="button" class="btn btn-sm" onClick={() => setDeleteDlg(null)}>
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-sm"
              onClick={() => handleConfirmDeleteDlg(false)}
            >
              Keep Results (Soft)
            </button>
            <button
              type="button"
              class="btn btn-danger btn-sm"
              onClick={() => handleConfirmDeleteDlg(true)}
            >
              Delete Permanently (Hard)
            </button>
          </>
        }
      >
        <Show when={deleteDlg()}>
          {(d) => (
            <div class="flex flex-col gap-2 text-sm">
              <p style={{ color: 'var(--text)' }}>
                Are you sure you want to delete <strong>{d().name}</strong>?
              </p>
              <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                You can keep the execution results (Soft Delete) or delete everything permanently (Hard Delete).
              </p>
            </div>
          )}
        </Show>
      </Modal>

      {/* Import Templates Modal (Checklists / Flows) */}
      <Modal
        open={importState() !== null}
        onClose={() => {
          if (!importState()?.importing) setImportState(null);
        }}
        title={importState()?.kind === 'flows' ? 'Import Flows' : 'Import Checklists'}
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={importState()?.importing}
              onClick={() => setImportState(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={!importState() || importState().selected.length === 0 || importState().importing}
              onClick={submitImportTemplates}
            >
              <Show when={importState()?.importing}>
                <Loader2 class="h-3.5 w-3.5 animate-spin" />
              </Show>
              <span>Import Selected ({importState()?.selected.length || 0})</span>
            </button>
          </>
        }
      >
        <Show when={importState()}>
          {(st) => (
            <div class="flex flex-col gap-3">
              <Show when={domains().length > 0}>
                <label class="flex flex-col gap-1 text-xs">
                  <span style={{ color: 'var(--text-muted)' }}>Target AD Domain (optional)</span>
                  <select
                    class="input text-xs"
                    value={st().domainId}
                    onChange={(e) =>
                      setImportState((prev) =>
                        prev ? { ...prev, domainId: e.currentTarget.value } : prev
                      )
                    }
                  >
                    <option value="">No domain (global)</option>
                    <For each={domains()}>
                      {(d) => <option value={String(d.id)}>{d.name}</option>}
                    </For>
                  </select>
                </label>
              </Show>

              <Show
                when={!st().loading}
                fallback={
                  <div class="flex items-center gap-2 py-6 text-xs" style={{ color: 'var(--text-muted)' }}>
                    <Loader2 class="h-4 w-4 animate-spin" />
                    <span>Loading templates...</span>
                  </div>
                }
              >
                <Show
                  when={st().templates.length > 0}
                  fallback={
                    <div class="py-6 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                      No templates found in Library
                    </div>
                  }
                >
                  <div class="flex flex-col gap-1.5">
                    <For each={st().templates}>
                      {(t) => (
                        <label
                          class="flex cursor-pointer items-start gap-2 rounded border p-2.5 hover:bg-[var(--surface-2)]"
                          style={{ 'border-color': 'var(--border)' }}
                        >
                          <input
                            type="checkbox"
                            class="mt-0.5"
                            checked={st().selected.includes(t.id)}
                            onChange={() => toggleImportTemplate(t.id)}
                          />
                          <div class="min-w-0 flex-1">
                            <div class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                              {t.name}
                            </div>
                            <Show when={t.description}>
                              <div class="mt-0.5 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                                {t.description}
                              </div>
                            </Show>
                            <div class="mt-0.5 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                              {t.meta}
                            </div>
                          </div>
                        </label>
                      )}
                    </For>
                  </div>
                </Show>
              </Show>
            </div>
          )}
        </Show>
      </Modal>

      {/* Bulk Delete Modal (Checklist / Flows) */}
      <BulkDeleteModal
        open={bulkKind() !== null}
        title={bulkKind() === 'flows' ? 'Delete Flows' : 'Delete Checklist Groups / Items'}
        rows={bulkRows()}
        onDelete={handleBulkDelete}
        onClose={() => setBulkKind(null)}
      />

      {/* Run Flow Modal */}
      <FlowRunModal
        open={flowRunTarget() !== null}
        flow={flowRunTarget()}
        projectId={projectId()}
        onStarted={(runId) => navigate(`/flow-run/${encodeURIComponent(runId)}`)}
        onClose={() => setFlowRunTarget(null)}
      />

      {/* Single Flow Delete Confirm */}
      <Confirm
        open={flowDeleteTarget() !== null}
        title="Delete Flow"
        message={`Are you sure you want to delete "${flowDeleteTarget()?.name || ''}"?`}
        confirmLabel="Delete"
        cancelLabel="Cancel"
        danger
        onConfirm={handleConfirmFlowDelete}
        onCancel={() => setFlowDeleteTarget(null)}
      />
    </div>
  );
}

export default ProjectScreen;
