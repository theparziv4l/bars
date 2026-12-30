import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import {
  ArrowDown,
  ArrowUp,
  Download,
  FileOutput,
  LayoutGrid,
  List,
  Plus,
  Search,
  Trash2,
  X,
  CheckCircle2,
  Ban,
  Save,
  Loader2,
} from 'lucide-solid';
import { hostsApi, projectsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import Modal from './Modal.jsx';
import Confirm from './Confirm.jsx';
import VirtualList from './VirtualList.jsx';

const VIEW_STORAGE_KEY = 'rustabars_assets_view';
const SEARCH_DEBOUNCE_MS = 300;
const LIST_ROW_HEIGHT = 42;
const GRID_ROW_HEIGHT = 124;
const GRID_GAP = 10;

// F29: per-project filter state persisted in module-level Map keyed by projectId.
const filterStateByProject = new Map();

function defaultFilterState() {
  return {
    search: '',
    tags: [],
    scope: 'all',
    domain: '',
    smbSigning: '',
    os: '',
    port: '',
    sortBy: 'discovered_at',
    sortDir: 'desc',
  };
}

function getStoredFilter(projectId) {
  const key = Number(projectId);
  if (!filterStateByProject.has(key)) {
    filterStateByProject.set(key, defaultFilterState());
  }
  const st = filterStateByProject.get(key);
  return {
    ...st,
    tags: [...st.tags],
  };
}

function setStoredFilter(projectId, next) {
  const key = Number(projectId);
  filterStateByProject.set(key, {
    ...next,
    tags: [...(next.tags || [])],
  });
}

function loadViewMode() {
  try {
    return localStorage.getItem(VIEW_STORAGE_KEY) === 'list' ? 'list' : 'grid';
  } catch {
    return 'grid';
  }
}

function saveViewMode(mode) {
  try {
    localStorage.setItem(VIEW_STORAGE_KEY, mode);
  } catch {
    // ignore storage quota errors
  }
}

function displayNameOf(h) {
  if (!h) return '';
  if (h.display_name) return h.display_name;
  for (const val of [h.hostname, h.fqdn, h.ip_address]) {
    if (val && String(val).trim()) return String(val).trim();
  }
  return `Host #${h.id}`;
}

function smbSigningOf(h) {
  const v = h?.extra_data?.smb_signing;
  if (v === true || v === 1 || String(v).toLowerCase() === 'true') return true;
  if (v === false || v === 0 || String(v).toLowerCase() === 'false') return false;
  return null;
}

function domainOf(h) {
  const d = h?.extra_data?.domain;
  return typeof d === 'string' && d.trim() ? d.trim() : '';
}

function extractDomainNames(domainsProp) {
  if (!Array.isArray(domainsProp)) return [];
  const out = [];
  for (const entry of domainsProp) {
    if (!entry) continue;
    const obj = entry.domain && typeof entry.domain === 'object' ? entry.domain : entry;
    const name = typeof obj === 'string' ? obj : obj.name;
    if (name && String(name).trim()) out.push(String(name).trim());
  }
  return out;
}

// F22: numeric IP sorting for client-side .txt export.
function parseIpv4(ip) {
  const parts = String(ip).split('.');
  if (parts.length !== 4) return null;
  let num = 0;
  for (const p of parts) {
    if (!/^\d+$/.test(p)) return null;
    const n = Number(p);
    if (n < 0 || n > 255) return null;
    num = num * 256 + n;
  }
  return num;
}

function compareIps(a, b) {
  const a4 = parseIpv4(a);
  const b4 = parseIpv4(b);
  if (a4 !== null && b4 !== null) return a4 - b4;
  if (a4 !== null) return -1;
  if (b4 !== null) return 1;
  return String(a).localeCompare(String(b));
}

function exportableIps(rows) {
  const seen = new Set();
  const ips = [];
  for (const h of rows) {
    if (h.excluded) continue;
    const ip = h.ip_address ? String(h.ip_address).trim() : '';
    if (!ip || seen.has(ip)) continue;
    seen.add(ip);
    ips.push(ip);
  }
  ips.sort(compareIps);
  return ips;
}

function downloadTextBlob(filename, content) {
  const blob = new Blob([content], { type: 'text/plain;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function plural(n, one, many) {
  return `${n} ${n === 1 ? one : many}`;
}

function emptyStateCopy(tagsSelected, searching) {
  if (tagsSelected) {
    return {
      title: 'No hosts with selected tags',
      hint: 'Clear the tag filter or run service scans to discover more hosts',
    };
  }
  if (searching) {
    return {
      title: 'No matching hosts found',
      hint: 'Try a different search term',
    };
  }
  return {
    title: 'No hosts discovered yet',
    hint: 'Run reconnaissance tasks to discover hosts',
  };
}

function smbLabel(val) {
  if (val === 'true') return 'Enabled';
  if (val === 'false') return 'Disabled';
  return 'Unknown';
}

function SmbBadge(props) {
  const val = () => smbSigningOf(props.host);
  return (
    <Show when={val() !== null} fallback={<span class="text-xs opacity-45">—</span>}>
      <span
        class={`inline-flex items-center rounded border px-1.5 py-0 text-[11px] leading-5 font-medium whitespace-nowrap ${
          val()
            ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:border-emerald-500/50 dark:bg-emerald-950 dark:text-emerald-300'
            : 'border-red-500/40 bg-red-500/15 text-red-700 dark:border-red-500/50 dark:bg-red-950 dark:text-red-300'
        }`}
      >
        {val() ? 'Enabled' : 'Disabled'}
      </span>
    </Show>
  );
}

export function AssetsPanel(props) {
  const live = useLive();

  const [viewMode, setViewMode] = createSignal(loadViewMode());
  const [hosts, setHosts] = createSignal([]);
  const [total, setTotal] = createSignal(0);
  const [allTags, setAllTags] = createSignal([]);
  const [filterOptions, setFilterOptions] = createSignal({
    os_values: [],
    smb_signing_values: [],
    domain_values: [],
  });
  const [loading, setLoading] = createSignal(false);
  const [busyAction, setBusyAction] = createSignal(false);

  // Active filter signals synced to filterStateByProject Map.
  const initialFilter = getStoredFilter(props.projectId);
  const [searchInput, setSearchInput] = createSignal(initialFilter.search);
  const [appliedSearch, setAppliedSearch] = createSignal(initialFilter.search);
  const [selectedTags, setSelectedTags] = createSignal(initialFilter.tags);
  const [scope, setScope] = createSignal(initialFilter.scope);
  const [domainFilter, setDomainFilter] = createSignal(initialFilter.domain);
  const [smbFilter, setSmbFilter] = createSignal(initialFilter.smbSigning);
  const [osFilter, setOsFilter] = createSignal(initialFilter.os);
  const [portFilter, setPortFilter] = createSignal(initialFilter.port);
  const [sortBy, setSortBy] = createSignal(initialFilter.sortBy);
  const [sortDir, setSortDir] = createSignal(initialFilter.sortDir);

  // Selection state.
  const [selectedIds, setSelectedIds] = createSignal(new Set());

  // Modals.
  const [addOpen, setAddOpen] = createSignal(false);
  const [addIp, setAddIp] = createSignal('');
  const [addHostname, setAddHostname] = createSignal('');
  const [addFqdn, setAddFqdn] = createSignal('');
  const [addOs, setAddOs] = createSignal('');
  const [addNotes, setAddNotes] = createSignal('');
  const [addError, setAddError] = createSignal('');
  const [addBusy, setAddBusy] = createSignal(false);
  const [deleteTarget, setDeleteTarget] = createSignal(null);

  // Grid container width for virtualized chunk rows.
  let gridContainerEl;
  const [gridCols, setGridCols] = createSignal(3);

  let activeProjectId = props.projectId;
  let debounceTimer = null;
  let loadSeq = 0;

  function persistCurrentFilter(projectId) {
    if (projectId === undefined || projectId === null) return;
    setStoredFilter(projectId, {
      search: appliedSearch(),
      tags: selectedTags(),
      scope: scope(),
      domain: domainFilter(),
      smbSigning: smbFilter(),
      os: osFilter(),
      port: portFilter(),
      sortBy: sortBy(),
      sortDir: sortDir(),
    });
  }

  function applyProjectFilter(projectId) {
    const st = getStoredFilter(projectId);
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    setSearchInput(st.search);
    setAppliedSearch(st.search);
    setSelectedTags(st.tags);
    setScope(st.scope);
    setDomainFilter(st.domain);
    setSmbFilter(st.smbSigning);
    setOsFilter(st.os);
    setPortFilter(st.port);
    setSortBy(st.sortBy);
    setSortDir(st.sortDir);
  }

  // Restore per-project filters & clear selection when projectId changes.
  createEffect(() => {
    const pid = props.projectId;
    if (pid === activeProjectId) return;
    activeProjectId = pid;
    setSelectedIds(new Set());
    setHosts([]);
    setTotal(0);
    setAllTags([]);
    applyProjectFilter(pid);
  });

  // Persist filters whenever any filter changes.
  createEffect(() => {
    const pid = props.projectId;
    appliedSearch();
    selectedTags();
    scope();
    domainFilter();
    smbFilter();
    osFilter();
    portFilter();
    sortBy();
    sortDir();
    persistCurrentFilter(pid);
  });

  onCleanup(() => {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
  });

  // Measure grid width for responsive virtualized rows.
  let gridResizeObserver;
  onMount(() => {
    const updateCols = () => {
      if (!gridContainerEl) return;
      const w = gridContainerEl.clientWidth || 900;
      const cols = Math.max(1, Math.floor((w + GRID_GAP) / (300 + GRID_GAP)));
      setGridCols(cols);
    };
    updateCols();
    if (typeof ResizeObserver !== 'undefined') {
      gridResizeObserver = new ResizeObserver(updateCols);
      if (gridContainerEl) gridResizeObserver.observe(gridContainerEl);
    }
  });

  onCleanup(() => {
    if (gridResizeObserver) gridResizeObserver.disconnect();
  });

  function onSearchInputChange(value) {
    setSearchInput(value);
    if (debounceTimer !== null) clearTimeout(debounceTimer);
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      setAppliedSearch(value);
    }, SEARCH_DEBOUNCE_MS);
  }

  function clearSearch() {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    setSearchInput('');
    setAppliedSearch('');
  }

  function buildListParams() {
    const params = {};
    const q = appliedSearch().trim();
    if (q) params.search = q;
    const tags = selectedTags();
    if (tags.length > 0) params.tags = tags;
    const sc = scope();
    if (sc === 'in') params.excluded = 'false';
    else if (sc === 'excluded') params.excluded = 'true';
    const dom = domainFilter();
    if (dom) params.domain = dom;
    const smb = smbFilter();
    if (smb) params.smb_signing = smb;
    const os = osFilter();
    if (os) params.os = os;
    const portStr = portFilter().trim();
    if (portStr && /^\d+$/.test(portStr)) params.port = Number(portStr);
    const sb = sortBy();
    if (sb) {
      params.sort_by = sb;
      params.sort_dir = sortDir();
    }
    return params;
  }

  async function loadAll(pid, params) {
    if (!pid) return;
    const seq = ++loadSeq;
    setLoading(true);
    try {
      const [hostsRes, tagsRes, optsRes] = await Promise.all([
        hostsApi.list(pid, params),
        hostsApi.tags(pid).catch(() => ({ tags: [] })),
        hostsApi.filterOptions(pid).catch(() => ({
          os_values: [],
          smb_signing_values: [],
          domain_values: [],
        })),
      ]);
      if (seq !== loadSeq) return;
      const list = Array.isArray(hostsRes?.hosts) ? hostsRes.hosts : [];
      setHosts(list);
      setTotal(Number(hostsRes?.total ?? list.length));
      setAllTags(Array.isArray(tagsRes?.tags) ? tagsRes.tags : []);
      setFilterOptions({
        os_values: Array.isArray(optsRes?.os_values) ? optsRes.os_values : [],
        smb_signing_values: Array.isArray(optsRes?.smb_signing_values) ? optsRes.smb_signing_values : [],
        domain_values: Array.isArray(optsRes?.domain_values) ? optsRes.domain_values : [],
      });
      // Keep selection restricted to currently loaded hosts.
      const validIds = new Set(list.map((h) => h.id));
      setSelectedIds((prev) => {
        if (prev.size === 0) return prev;
        let changed = false;
        const next = new Set();
        for (const id of prev) {
          if (validIds.has(id)) next.add(id);
          else changed = true;
        }
        return changed ? next : prev;
      });
    } catch (err) {
      if (seq !== loadSeq) return;
      toast.error(err.message || 'Failed to load hosts');
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  // Reload reactively on projectId, filter changes, or live generation bump.
  createEffect(() => {
    const pid = props.projectId;
    live.generation();
    const params = buildListParams();
    loadAll(pid, params);
  });

  function switchView(mode) {
    setViewMode(mode);
    saveViewMode(mode);
  }

  function toggleTag(tag) {
    setSelectedTags((prev) =>
      prev.includes(tag) ? prev.filter((t) => t !== tag) : [...prev, tag]
    );
  }

  function clearDropdownFilters() {
    setScope('all');
    setDomainFilter('');
    setSmbFilter('');
    setOsFilter('');
    setPortFilter('');
  }

  const dropdownsActive = createMemo(
    () =>
      scope() !== 'all' ||
      domainFilter() !== '' ||
      smbFilter() !== '' ||
      osFilter() !== '' ||
      portFilter().trim() !== ''
  );

  // Merge backend domain_values with props.domains (supports undefined, plain AdDomain[], or { domain }[]).
  const domainChoices = createMemo(() => {
    const set = new Set(filterOptions().domain_values || []);
    for (const name of extractDomainNames(props.domains)) {
      set.add(name);
    }
    if (domainFilter()) set.add(domainFilter());
    return Array.from(set).sort((a, b) => a.localeCompare(b));
  });

  const osChoices = createMemo(() => {
    const set = new Set(filterOptions().os_values || []);
    if (osFilter()) set.add(osFilter());
    return Array.from(set).sort((a, b) => a.localeCompare(b));
  });

  const smbChoices = createMemo(() => {
    const vals = filterOptions().smb_signing_values || [];
    const set = new Set(vals.length > 0 ? vals : ['true', 'false', 'unknown']);
    if (smbFilter()) set.add(smbFilter());
    return Array.from(set);
  });

  function toggleSort(column) {
    if (sortBy() === column && sortDir() === 'asc') {
      setSortDir('desc');
    } else {
      setSortBy(column);
      setSortDir('asc');
    }
  }

  function sortArrow(column) {
    if (sortBy() !== column) return null;
    return sortDir() === 'asc' ? <ArrowUp class="h-3 w-3 shrink-0" /> : <ArrowDown class="h-3 w-3 shrink-0" />;
  }

  // Selection helpers.
  const allSelected = createMemo(() => {
    const list = hosts();
    return list.length > 0 && selectedIds().size === list.length;
  });

  const selectedHosts = createMemo(() => {
    const sel = selectedIds();
    if (sel.size === 0) return [];
    return hosts().filter((h) => sel.has(h.id));
  });

  const selectionSummary = createMemo(() => {
    const sel = selectedHosts();
    const inScope = sel.filter((h) => !h.excluded);
    const excludedCount = sel.length - inScope.length;
    const ips = exportableIps(sel);
    return {
      total: sel.length,
      inScopeIds: inScope.map((h) => h.id),
      allIds: sel.map((h) => h.id),
      excludedCount,
      ips,
      anyIn: inScope.length > 0,
      anyOut: excludedCount > 0,
    };
  });

  function toggleSelect(id, e) {
    if (e) e.stopPropagation();
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function toggleSelectAll() {
    const list = hosts();
    if (allSelected()) {
      setSelectedIds(new Set());
    } else {
      setSelectedIds(new Set(list.map((h) => h.id)));
    }
  }

  function handleDownloadIps() {
    const { ips } = selectionSummary();
    if (ips.length === 0) return;
    downloadTextBlob(`targets_project_${props.projectId}.txt`, `${ips.join('\n')}\n`);
    toast.info(`Downloaded ${plural(ips.length, 'IP', 'IPs')}`);
  }

  async function handleSaveIpsToProject() {
    const { inScopeIds } = selectionSummary();
    if (inScopeIds.length === 0 || busyAction()) return;
    setBusyAction(true);
    try {
      const res = await projectsApi.exportIps(props.projectId, inScopeIds);
      toast.info(res?.message || 'IPs saved to project');
    } catch (err) {
      toast.error(`Failed to export IPs: ${err.message || 'Unknown error'}`);
    } finally {
      setBusyAction(false);
    }
  }

  async function handleBulkScope(excluded) {
    const { allIds } = selectionSummary();
    if (allIds.length === 0 || busyAction()) return;
    setBusyAction(true);
    try {
      const res = await hostsApi.bulkScope(allIds, excluded);
      const count = Number(res?.updated ?? allIds.length);
      toast.info(
        `${plural(count, 'host', 'hosts')} ${excluded ? 'excluded from' : 'returned to'} scope`
      );
      setSelectedIds(new Set());
      await loadAll(props.projectId, buildListParams());
    } catch (err) {
      toast.error(`Failed to update scope: ${err.message || 'Unknown error'}`);
    } finally {
      setBusyAction(false);
    }
  }

  async function handleExportServices() {
    if (busyAction()) return;
    setBusyAction(true);
    try {
      const res = await projectsApi.exportServices(props.projectId);
      toast.info(res?.message || 'Services exported successfully');
    } catch (err) {
      toast.error(`Failed to export services: ${err.message || 'Unknown error'}`);
    } finally {
      setBusyAction(false);
    }
  }

  // Add Host modal.
  function openAddModal() {
    setAddIp('');
    setAddHostname('');
    setAddFqdn('');
    setAddOs('');
    setAddNotes('');
    setAddError('');
    setAddOpen(true);
  }

  function closeAddModal() {
    if (addBusy()) return;
    setAddOpen(false);
    setAddError('');
  }

  async function handleAddHost(e) {
    if (e) e.preventDefault();
    const ip = addIp().trim();
    const hostname = addHostname().trim();
    if (!ip && !hostname) {
      setAddError('Enter an IP address or hostname.');
      return;
    }
    setAddBusy(true);
    setAddError('');
    const payload = {
      ...(ip ? { ip_address: ip } : {}),
      ...(hostname ? { hostname } : {}),
      ...(addFqdn().trim() ? { fqdn: addFqdn().trim() } : {}),
      os_info: addOs().trim() || 'Unknown',
      ...(addNotes().trim() ? { notes: addNotes().trim() } : {}),
    };
    try {
      await hostsApi.create(props.projectId, payload);
      toast.info('Host added');
      setAddOpen(false);
      await loadAll(props.projectId, buildListParams());
    } catch (err) {
      // Surface exact 409 duplicate IP error inline without closing modal.
      setAddError(err.message || 'Failed to add host');
    } finally {
      setAddBusy(false);
    }
  }

  // Delete host confirm.
  async function handleConfirmDelete() {
    const target = deleteTarget();
    setDeleteTarget(null);
    if (!target) return;
    try {
      await hostsApi.delete(target.id);
      toast.info('Host deleted');
      setSelectedIds((prev) => {
        if (!prev.has(target.id)) return prev;
        const next = new Set(prev);
        next.delete(target.id);
        return next;
      });
      await loadAll(props.projectId, buildListParams());
    } catch (err) {
      toast.error(`Failed to delete host: ${err.message || 'Unknown error'}`);
    }
  }

  const gridRows = createMemo(() => {
    const list = hosts();
    const cols = gridCols();
    const out = [];
    for (let i = 0; i < list.length; i += cols) {
      out.push(list.slice(i, i + cols));
    }
    return out;
  });

  const emptyInfo = createMemo(() =>
    emptyStateCopy(selectedTags().length > 0, appliedSearch().trim().length > 0)
  );

  return (
    <div class="flex h-full min-h-0 flex-col gap-2.5">
      {/* Toolbar */}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <h2 class="text-sm font-semibold tabular-nums" style={{ color: 'var(--text)' }}>
            Discovered Hosts ({total()})
          </h2>
          <div class="relative flex items-center">
            <Search
              class="pointer-events-none absolute left-2 h-3.5 w-3.5"
              style={{ color: 'var(--text-muted)' }}
            />
            <input
              type="text"
              class="input w-56 py-1 pl-7 pr-6 text-xs"
              placeholder="Search hosts..."
              value={searchInput()}
              onInput={(e) => onSearchInputChange(e.currentTarget.value)}
            />
            <Show when={searchInput()}>
              <button
                type="button"
                class="absolute right-1.5 rounded p-0.5 hover:bg-black/10 dark:hover:bg-white/10"
                title="Clear search"
                onClick={clearSearch}
              >
                <X class="h-3 w-3" style={{ color: 'var(--text-muted)' }} />
              </button>
            </Show>
          </div>
          <Show when={loading()}>
            <Loader2 class="h-4 w-4 animate-spin" style={{ color: 'var(--text-muted)' }} />
          </Show>
        </div>

        <div class="flex flex-wrap items-center gap-1.5">
          <div
            class="inline-flex overflow-hidden rounded border"
            style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
          >
            <button
              type="button"
              class={`inline-flex items-center gap-1 px-2 py-1 text-xs font-medium transition-colors ${
                viewMode() === 'grid'
                  ? 'bg-[var(--accent)] text-white'
                  : 'hover:bg-[var(--border)]'
              }`}
              title="Grid View"
              onClick={() => switchView('grid')}
            >
              <LayoutGrid class="h-3.5 w-3.5" />
              Grid
            </button>
            <button
              type="button"
              class={`inline-flex items-center gap-1 border-l px-2 py-1 text-xs font-medium transition-colors ${
                viewMode() === 'list'
                  ? 'bg-[var(--accent)] text-white'
                  : 'hover:bg-[var(--border)]'
              }`}
              style={{ 'border-color': 'var(--border)' }}
              title="List View"
              onClick={() => switchView('list')}
            >
              <List class="h-3.5 w-3.5" />
              List
            </button>
          </div>

          <button type="button" class="btn btn-sm" onClick={openAddModal}>
            <Plus class="h-3.5 w-3.5" />
            Add Host
          </button>

          <button
            type="button"
            class="btn btn-sm"
            disabled={busyAction()}
            title="Export service lists to project folder"
            onClick={handleExportServices}
          >
            <FileOutput class="h-3.5 w-3.5" />
            Export Services
          </button>
        </div>
      </div>

      {/* Tag chips (OR multi-select) */}
      <Show when={allTags().length > 0}>
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
            Filter by tag:
          </span>
          <For each={allTags()}>
            {(tag) => {
              const active = () => selectedTags().includes(tag);
              return (
                <button
                  type="button"
                  class={`rounded border px-2 py-0.5 text-xs font-medium transition-colors ${
                    active()
                      ? 'border-[var(--accent)] bg-[var(--accent)] text-white'
                      : 'border-[var(--border)] bg-[var(--surface-2)] hover:border-[var(--accent)]'
                  }`}
                  onClick={() => toggleTag(tag)}
                >
                  {tag}
                </button>
              );
            }}
          </For>
          <Show when={selectedTags().length > 0}>
            <button
              type="button"
              class="text-xs font-medium text-[var(--accent)] hover:underline"
              onClick={() => setSelectedTags([])}
            >
              Clear tags
            </button>
          </Show>
        </div>
      </Show>

      {/* 5 AND Filters */}
      <div class="flex flex-wrap items-center gap-2">
        <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
          Filters:
        </span>

        <select
          class="input w-36 py-1 text-xs"
          value={scope()}
          onChange={(e) => setScope(e.currentTarget.value)}
        >
          <option value="all">Scope: All</option>
          <option value="in">In scope</option>
          <option value="excluded">Excluded</option>
        </select>

        <Show when={domainChoices().length > 0}>
          <select
            class="input w-44 py-1 text-xs"
            value={domainFilter()}
            onChange={(e) => setDomainFilter(e.currentTarget.value)}
          >
            <option value="">Domain: All</option>
            <For each={domainChoices()}>{(d) => <option value={d}>{d}</option>}</For>
          </select>
        </Show>

        <select
          class="input w-40 py-1 text-xs"
          value={smbFilter()}
          onChange={(e) => setSmbFilter(e.currentTarget.value)}
        >
          <option value="">SMB Signing: All</option>
          <For each={smbChoices()}>
            {(v) => <option value={v}>{smbLabel(v)}</option>}
          </For>
        </select>

        <Show when={osChoices().length > 0}>
          <select
            class="input w-44 py-1 text-xs"
            value={osFilter()}
            onChange={(e) => setOsFilter(e.currentTarget.value)}
          >
            <option value="">OS: All</option>
            <For each={osChoices()}>{(os) => <option value={os}>{os}</option>}</For>
          </select>
        </Show>

        <input
          type="text"
          inputMode="numeric"
          class="input w-32 py-1 text-xs tabular-nums"
          placeholder="Port (e.g. 445)"
          value={portFilter()}
          onInput={(e) => setPortFilter(e.currentTarget.value)}
        />

        <Show when={dropdownsActive()}>
          <button type="button" class="btn btn-sm" onClick={clearDropdownFilters}>
            Clear filters
          </button>
        </Show>
      </div>

      {/* Selection Bar */}
      <Show when={selectionSummary().total > 0}>
        <div
          class="card flex flex-wrap items-center gap-2 px-3 py-2 text-xs"
          style={{
            'background-color': 'var(--surface-2)',
            'border-color': 'var(--accent)',
          }}
        >
          <strong class="tabular-nums">{selectionSummary().total} selected</strong>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            onClick={() => setSelectedIds(new Set())}
          >
            Clear
          </button>
          <Show when={selectionSummary().excludedCount > 0}>
            <span style={{ color: 'var(--text-muted)' }}>
              {plural(
                selectionSummary().excludedCount,
                'excluded host in selection',
                'excluded hosts in selection'
              )}{' '}
              will not be exported
            </span>
          </Show>

          <div class="ml-auto flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="btn btn-sm"
              disabled={selectionSummary().ips.length === 0}
              title="Download selected in-scope unique IPs as a .txt file"
              onClick={handleDownloadIps}
            >
              <Download class="h-3.5 w-3.5" />
              Download IPs ({selectionSummary().ips.length})
            </button>
            <button
              type="button"
              class="btn btn-sm"
              disabled={selectionSummary().ips.length === 0 || busyAction()}
              title="Save selected in-scope IPs to project scope/targets.txt"
              onClick={handleSaveIpsToProject}
            >
              <Save class="h-3.5 w-3.5" />
              Save IPs to Project ({selectionSummary().ips.length})
            </button>
            <Show when={selectionSummary().anyIn}>
              <button
                type="button"
                class="btn btn-sm border-red-500/40 text-red-600 hover:bg-red-500/15 dark:text-red-400"
                disabled={busyAction()}
                title="Mark selected hosts out of scope"
                onClick={() => handleBulkScope(true)}
              >
                <Ban class="h-3.5 w-3.5" />
                Exclude
              </button>
            </Show>
            <Show when={selectionSummary().anyOut}>
              <button
                type="button"
                class="btn btn-sm border-emerald-500/40 text-emerald-600 hover:bg-emerald-500/15 dark:text-emerald-400"
                disabled={busyAction()}
                title="Return selected hosts to scope"
                onClick={() => handleBulkScope(false)}
              >
                <CheckCircle2 class="h-3.5 w-3.5" />
                Include
              </button>
            </Show>
          </div>
        </div>
      </Show>

      {/* Body: Empty State / Virtualized List / Virtualized Grid */}
      <div
        ref={(el) => {
          gridContainerEl = el;
        }}
        class="min-h-0 flex-1"
      >
        <Show
          when={hosts().length > 0}
          fallback={
            <Show
              when={!loading()}
              fallback={
                <div
                  class="card flex h-48 items-center justify-center gap-2 text-sm"
                  style={{ color: 'var(--text-muted)' }}
                >
                  <Loader2 class="h-4 w-4 animate-spin" />
                  Loading hosts…
                </div>
              }
            >
              <div class="card flex h-48 flex-col items-center justify-center gap-2 p-6 text-center">
                <p class="text-sm font-medium" style={{ color: 'var(--text)' }}>
                  {emptyInfo().title}
                </p>
                <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                  {emptyInfo().hint}
                </p>
                <Show when={selectedTags().length > 0}>
                  <button
                    type="button"
                    class="btn btn-sm mt-1"
                    onClick={() => setSelectedTags([])}
                  >
                    Clear tag filter
                  </button>
                </Show>
              </div>
            </Show>
          }
        >
          <Show
            when={viewMode() === 'list'}
            fallback={
              <div class="flex h-full min-h-[260px] flex-col">
                <div class="mb-1.5 flex items-center justify-between text-xs" style={{ color: 'var(--text-muted)' }}>
                  <label class="inline-flex cursor-pointer items-center gap-1.5 select-none">
                    <input
                      type="checkbox"
                      checked={allSelected()}
                      onChange={toggleSelectAll}
                    />
                    Select all ({hosts().length})
                  </label>
                </div>
                <VirtualList
                  items={gridRows()}
                  rowHeight={GRID_ROW_HEIGHT}
                  overscan={4}
                  class="min-h-0 flex-1"
                >
                  {(row) => (
                    <div
                      class="grid pb-2.5"
                      style={{
                        'grid-template-columns': `repeat(${gridCols()}, minmax(0, 1fr))`,
                        gap: `${GRID_GAP}px`,
                        height: `${GRID_ROW_HEIGHT}px`,
                      }}
                    >
                      <For each={row}>
                        {(host) => {
                          const isSelected = () => selectedIds().has(host.id);
                          const dom = () => domainOf(host);
                          return (
                            <div
                              role="button"
                              tabIndex={0}
                              class={`card group flex h-full cursor-pointer flex-col justify-between overflow-hidden px-3 py-2.5 transition-colors hover:border-[var(--accent)] ${
                                host.excluded ? 'opacity-60 border-red-500/40' : ''
                              } ${isSelected() ? 'ring-1 ring-[var(--accent)] border-[var(--accent)]' : ''}`}
                              onClick={() => navigate(`/host/${host.id}`)}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter') navigate(`/host/${host.id}`);
                              }}
                            >
                              <div class="flex items-start justify-between gap-2">
                                <div class="flex min-w-0 items-center gap-2">
                                  <input
                                    type="checkbox"
                                    class="shrink-0"
                                    checked={isSelected()}
                                    onClick={(e) => e.stopPropagation()}
                                    onChange={() => toggleSelect(host.id)}
                                    aria-label={`Select ${displayNameOf(host)}`}
                                  />
                                  <span
                                    class="truncate text-sm font-semibold"
                                    style={{ color: 'var(--text)' }}
                                    title={displayNameOf(host)}
                                  >
                                    {displayNameOf(host)}
                                  </span>
                                  <Show when={host.excluded}>
                                    <span class="shrink-0 rounded border border-red-500/40 bg-red-500/15 px-1.5 py-0 text-[10px] leading-4 font-medium text-red-600 dark:text-red-300">
                                      Excluded
                                    </span>
                                  </Show>
                                </div>
                                <button
                                  type="button"
                                  class="btn btn-ghost btn-sm shrink-0 p-1 opacity-0 transition-opacity hover:text-red-500 group-hover:opacity-100 focus:opacity-100"
                                  title="Delete Host"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    setDeleteTarget(host);
                                  }}
                                >
                                  <Trash2 class="h-3.5 w-3.5" />
                                </button>
                              </div>

                              <div class="flex flex-col gap-1">
                                <Show when={host.ip_address}>
                                  <div
                                    class="truncate font-mono text-xs tabular-nums"
                                    style={{ color: 'var(--text)' }}
                                  >
                                    {host.ip_address}
                                  </div>
                                </Show>
                                <div class="flex min-w-0 items-center gap-1.5 overflow-hidden">
                                  <span
                                    class="truncate text-xs"
                                    style={{ color: 'var(--text-muted)' }}
                                    title={host.os_info || 'Unknown'}
                                  >
                                    {host.os_info || 'Unknown'}
                                  </span>
                                  <Show when={dom()}>
                                    <span class="shrink-0 rounded border border-purple-500/40 bg-purple-500/15 px-1.5 py-0 text-[10px] leading-4 font-medium text-purple-700 dark:text-purple-300">
                                      {dom()}
                                    </span>
                                  </Show>
                                </div>
                              </div>

                              <div
                                class="flex items-center justify-between text-[11px] tabular-nums"
                                style={{ color: 'var(--text-muted)' }}
                              >
                                <span>
                                  {host.service_count ?? host.services?.length ?? 0} services
                                  {' · '}
                                  {host.execution_count ?? 0} runs
                                  {' · '}
                                  {host.file_count ?? 0} files
                                </span>
                                <SmbBadge host={host} />
                              </div>
                            </div>
                          );
                        }}
                      </For>
                    </div>
                  )}
                </VirtualList>
              </div>
            }
          >
            {/* Virtualized List Table */}
            <div class="card flex h-full min-h-[260px] flex-col overflow-hidden">
              <div class="overflow-x-auto flex flex-col h-full min-h-0">
                <div class="min-w-[820px] flex flex-col h-full min-h-0">
                  {/* Sticky table header */}
                  <div
                    class="grid shrink-0 items-center border-b px-2 text-[11px] font-semibold uppercase tracking-wide select-none"
                    style={{
                      'grid-template-columns': '32px minmax(160px,1.6fr) 132px minmax(100px,1fr) minmax(130px,1.3fr) 104px 72px 72px 72px 56px',
                      height: '34px',
                      'border-color': 'var(--border)',
                      'background-color': 'var(--surface-2)',
                      color: 'var(--text-muted)',
                    }}
                  >
                    <div class="flex items-center justify-center">
                      <input
                        type="checkbox"
                        checked={allSelected()}
                        onChange={toggleSelectAll}
                        aria-label="Select all hosts"
                      />
                    </div>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('host')}
                    >
                      Host {sortArrow('host')}
                    </button>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('ip')}
                    >
                      IP {sortArrow('ip')}
                    </button>
                    <div>Domain</div>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('os_info')}
                    >
                      OS {sortArrow('os_info')}
                    </button>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('smb_signing')}
                    >
                      SMB Signing {sortArrow('smb_signing')}
                    </button>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('service_count')}
                    >
                      Services {sortArrow('service_count')}
                    </button>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('execution_count')}
                    >
                      Runs {sortArrow('execution_count')}
                    </button>
                    <button
                      type="button"
                      class="flex items-center gap-1 text-left hover:text-[var(--text)]"
                      onClick={() => toggleSort('file_count')}
                    >
                      Files {sortArrow('file_count')}
                    </button>
                    <div class="text-right pr-1">Del</div>
                  </div>

                  {/* Virtualized rows */}
                  <VirtualList
                    items={hosts()}
                    rowHeight={LIST_ROW_HEIGHT}
                    overscan={10}
                    class="min-h-0 flex-1"
                  >
                    {(host, index) => {
                      const isSelected = () => selectedIds().has(host.id);
                      const dom = () => domainOf(host);
                      return (
                        <div
                          class={`grid h-full cursor-pointer items-center border-b px-2 text-xs transition-colors hover:bg-[var(--surface-2)] ${
                            index % 2 === 1 ? 'bg-black/[0.015] dark:bg-white/[0.02]' : ''
                          } ${isSelected() ? 'bg-blue-500/10' : ''} ${
                            host.excluded ? 'opacity-60' : ''
                          }`}
                          style={{
                            'grid-template-columns': '32px minmax(160px,1.6fr) 132px minmax(100px,1fr) minmax(130px,1.3fr) 104px 72px 72px 72px 56px',
                            'border-color': 'var(--border)',
                          }}
                          onClick={() => navigate(`/host/${host.id}`)}
                        >
                          <div
                            class="flex items-center justify-center"
                            onClick={(e) => e.stopPropagation()}
                          >
                            <input
                              type="checkbox"
                              checked={isSelected()}
                              onChange={() => toggleSelect(host.id)}
                              aria-label={`Select ${displayNameOf(host)}`}
                            />
                          </div>
                          <div class="flex min-w-0 items-center gap-1.5 pr-2">
                            <span
                              class="truncate font-medium text-[var(--accent)] hover:underline"
                              title={displayNameOf(host)}
                            >
                              {displayNameOf(host)}
                            </span>
                            <Show when={host.excluded}>
                              <span class="shrink-0 rounded border border-red-500/40 bg-red-500/15 px-1 py-0 text-[10px] leading-4 font-medium text-red-600 dark:text-red-300">
                                Excluded
                              </span>
                            </Show>
                          </div>
                          <div
                            class="truncate pr-2 font-mono tabular-nums"
                            style={{ color: 'var(--text)' }}
                          >
                            {host.ip_address || '—'}
                          </div>
                          <div class="min-w-0 pr-2">
                            <Show when={dom()} fallback={<span class="opacity-45">—</span>}>
                              <span class="inline-block max-w-full truncate rounded border border-purple-500/40 bg-purple-500/15 px-1.5 py-0 text-[10px] leading-4 font-medium text-purple-700 dark:text-purple-300">
                                {dom()}
                              </span>
                            </Show>
                          </div>
                          <div
                            class="truncate pr-2"
                            style={{ color: 'var(--text-muted)' }}
                            title={host.os_info || 'Unknown'}
                          >
                            {host.os_info || 'Unknown'}
                          </div>
                          <div class="pr-2">
                            <SmbBadge host={host} />
                          </div>
                          <div class="tabular-nums" style={{ color: 'var(--text)' }}>
                            {host.service_count ?? host.services?.length ?? 0}
                          </div>
                          <div class="tabular-nums" style={{ color: 'var(--text-muted)' }}>
                            {host.execution_count ?? 0}
                          </div>
                          <div class="tabular-nums" style={{ color: 'var(--text-muted)' }}>
                            {host.file_count ?? 0}
                          </div>
                          <div class="flex justify-end">
                            <button
                              type="button"
                              class="btn btn-ghost btn-sm p-1 hover:text-red-500"
                              title="Delete Host"
                              onClick={(e) => {
                                e.stopPropagation();
                                setDeleteTarget(host);
                              }}
                            >
                              <Trash2 class="h-3.5 w-3.5" />
                            </button>
                          </div>
                        </div>
                      );
                    }}
                  </VirtualList>
                </div>
              </div>
            </div>
          </Show>
        </Show>
      </div>

      {/* Add Host Modal */}
      <Modal
        open={addOpen()}
        onClose={closeAddModal}
        title="Add Host"
        width="md"
        footer={
          <>
            <button type="button" class="btn btn-sm" onClick={closeAddModal} disabled={addBusy()}>
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={addBusy()}
              onClick={handleAddHost}
            >
              {addBusy() ? 'Adding…' : 'Add Host'}
            </button>
          </>
        }
      >
        <form class="flex flex-col gap-3" onSubmit={handleAddHost}>
          <Show when={addError()}>
            <div class="rounded border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-300">
              {addError()}
            </div>
          </Show>

          <label class="flex flex-col gap-1 text-xs">
            <span class="font-medium" style={{ color: 'var(--text)' }}>
              IP Address
            </span>
            <input
              type="text"
              class="input font-mono"
              placeholder="192.168.1.10"
              autofocus
              value={addIp()}
              onInput={(e) => setAddIp(e.currentTarget.value)}
            />
          </label>

          <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label class="flex flex-col gap-1 text-xs">
              <span class="font-medium" style={{ color: 'var(--text)' }}>
                Hostname (optional)
              </span>
              <input
                type="text"
                class="input"
                placeholder="dc01"
                value={addHostname()}
                onInput={(e) => setAddHostname(e.currentTarget.value)}
              />
            </label>
            <label class="flex flex-col gap-1 text-xs">
              <span class="font-medium" style={{ color: 'var(--text)' }}>
                FQDN (optional)
              </span>
              <input
                type="text"
                class="input"
                placeholder="dc01.corp.local"
                value={addFqdn()}
                onInput={(e) => setAddFqdn(e.currentTarget.value)}
              />
            </label>
          </div>

          <label class="flex flex-col gap-1 text-xs">
            <span class="font-medium" style={{ color: 'var(--text)' }}>
              OS Info (optional)
            </span>
            <input
              type="text"
              class="input"
              placeholder="Unknown"
              value={addOs()}
              onInput={(e) => setAddOs(e.currentTarget.value)}
            />
          </label>

          <label class="flex flex-col gap-1 text-xs">
            <span class="font-medium" style={{ color: 'var(--text)' }}>
              Notes (optional)
            </span>
            <textarea
              class="input min-h-[60px] resize-y"
              placeholder="Initial notes..."
              value={addNotes()}
              onInput={(e) => setAddNotes(e.currentTarget.value)}
            />
          </label>

          <button type="submit" class="hidden" aria-hidden="true" />
        </form>
      </Modal>

      {/* Delete Confirm */}
      <Confirm
        open={Boolean(deleteTarget())}
        title="Delete Host"
        message={
          deleteTarget()
            ? `Are you sure you want to delete "${displayNameOf(deleteTarget())}"? This will remove its services and discovered files.`
            : ''
        }
        confirmLabel="Delete"
        danger={true}
        onConfirm={handleConfirmDelete}
        onCancel={() => setDeleteTarget(null)}
      />
    </div>
  );
}

export default AssetsPanel;
