import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { Loader2, Play, Search } from 'lucide-solid';
import { flowsApi, hostsApi } from '../lib/api.js';
import { toast } from '../lib/toast.js';
import Modal from './Modal.jsx';
import Confirm from './Confirm.jsx';

// Numeric IPv4 sort key (F22); empty IPs go last, non-IPv4 sorts lexically after IPv4.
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

function manualTargets(text) {
  return String(text || '')
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
}

function parseVars(text) {
  const trimmed = String(text || '').trim();
  if (!trimmed) return { ok: true, value: {} };
  try {
    const parsed = JSON.parse(trimmed);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return { ok: true, value: parsed };
    }
    return { ok: false, error: 'Variables must be a JSON object' };
  } catch (err) {
    return { ok: false, error: `Variables are not valid JSON: ${err.message}` };
  }
}

function buildStartRequest(hosts, selectedIds, manualText, varsText) {
  const varsRes = parseVars(varsText);
  if (!varsRes.ok) return { ok: false, error: varsRes.error };

  const manual = manualTargets(manualText);
  const selectedSet = new Set(selectedIds);
  const hostId = selectedIds.length === 1 && manual.length === 0 ? selectedIds[0] : undefined;
  const target = manual.length === 1 ? manual[0] : undefined;
  const targets =
    manual.length > 0
      ? manual
      : hosts
          .filter((h) => selectedSet.has(h.id) && String(h.ip_address || '').trim().length > 0)
          .map((h) => String(h.ip_address).trim());

  if (targets.length === 0 && selectedIds.length > 0) {
    return { ok: false, error: 'Selected hosts have no IP address' };
  }

  const payload = { variables: varsRes.value };
  if (target !== undefined) payload.target = target;
  if (targets.length > 0) payload.targets = targets;
  if (hostId !== undefined) payload.host_id = hostId;
  return { ok: true, payload };
}

function hostDomain(h) {
  const d = h?.extra_data?.domain;
  return typeof d === 'string' && d.trim() ? d.trim() : '';
}

function hostTags(h) {
  return Array.isArray(h?.tags) ? h.tags.filter((t) => typeof t === 'string' && t) : [];
}

function hostLabel(h) {
  const ip = String(h?.ip_address || '').trim();
  const hostname = String(h?.hostname || '').trim();
  if (ip && hostname) return `${ip} (${hostname})`;
  if (ip) return ip;
  if (hostname) return hostname;
  return h?.display_name || `Host #${h?.id}`;
}

export function FlowRunModal(props) {
  const [hosts, setHosts] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [selected, setSelected] = createSignal([]);
  const [search, setSearch] = createSignal('');
  const [domainFilter, setDomainFilter] = createSignal('');
  const [manual, setManual] = createSignal('');
  const [varsText, setVarsText] = createSignal('{}');
  const [submitting, setSubmitting] = createSignal(false);
  const [confirmPayload, setConfirmPayload] = createSignal(null);
  const [confirmMessage, setConfirmMessage] = createSignal('');

  let loadSeq = 0;

  createEffect(() => {
    const isOpen = Boolean(props.open);
    const pid = props.projectId;
    if (!isOpen) return;

    setSelected([]);
    setSearch('');
    setDomainFilter('');
    setManual('');
    setVarsText('{}');
    setSubmitting(false);
    setConfirmPayload(null);
    setConfirmMessage('');
    setHosts([]);

    if (pid == null) return;
    const seq = ++loadSeq;
    setLoading(true);
    hostsApi
      .list(pid, { excluded: false })
      .then((res) => {
        if (seq !== loadSeq) return;
        const raw = Array.isArray(res?.hosts) ? res.hosts : [];
        const inScope = raw.filter((h) => !h.excluded);
        inScope.sort((a, b) => compareIp(a.ip_address, b.ip_address));
        setHosts(inScope);
      })
      .catch(() => {
        if (seq !== loadSeq) return;
        toast.error('Failed to load hosts');
        setHosts([]);
      })
      .finally(() => {
        if (seq === loadSeq) setLoading(false);
      });
  });

  const domains = createMemo(() => {
    const set = new Set();
    for (const h of hosts()) {
      const d = hostDomain(h);
      if (d) set.add(d);
    }
    return Array.from(set).sort();
  });

  const filteredHosts = createMemo(() => {
    const dom = domainFilter();
    const q = search().trim().toLowerCase();
    return hosts().filter((h) => {
      if (dom && hostDomain(h) !== dom) return false;
      if (!q) return true;
      const ip = String(h.ip_address || '').toLowerCase();
      const hn = String(h.hostname || '').toLowerCase();
      const fqdn = String(h.fqdn || '').toLowerCase();
      const dn = String(h.display_name || '').toLowerCase();
      const tags = hostTags(h).join(' ').toLowerCase();
      return ip.includes(q) || hn.includes(q) || fqdn.includes(q) || dn.includes(q) || tags.includes(q);
    });
  });

  const selectedSet = createMemo(() => new Set(selected()));
  const varsCheck = createMemo(() => parseVars(varsText()));
  const manualList = createMemo(() => manualTargets(manual()));
  const inScopeWithIp = createMemo(
    () => hosts().filter((h) => String(h.ip_address || '').trim().length > 0).length
  );

  function toggleHost(id) {
    setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  }

  function selectAllFiltered() {
    const ids = filteredHosts().map((h) => h.id);
    setSelected((prev) => {
      const next = new Set(prev);
      for (const id of ids) next.add(id);
      return Array.from(next);
    });
  }

  function clearFiltered() {
    const drop = new Set(filteredHosts().map((h) => h.id));
    setSelected((prev) => prev.filter((id) => !drop.has(id)));
  }

  async function launch(payload) {
    const flowId = props.flow?.id;
    if (flowId == null || submitting()) return;
    setSubmitting(true);
    try {
      const res = await flowsApi.start(flowId, payload);
      toast.info('Flow execution started');
      const runId = res?.flow_execution_id;
      if (runId && typeof props.onStarted === 'function') {
        props.onStarted(runId);
      }
      if (typeof props.onClose === 'function') {
        props.onClose();
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to start flow');
    } finally {
      setSubmitting(false);
    }
  }

  function handleExecute() {
    if (submitting()) return;
    const req = buildStartRequest(hosts(), selected(), manual(), varsText());
    if (!req.ok) {
      toast.error(req.error);
      return;
    }
    const { payload } = req;
    const noTargets = (!payload.targets || payload.targets.length === 0) && payload.host_id == null;
    if (noTargets && inScopeWithIp() > 0) {
      setConfirmPayload(payload);
      setConfirmMessage(
        `No targets selected: runs against all ${inScopeWithIp()} in-scope hosts. Start anyway?`
      );
      return;
    }
    launch(payload);
  }

  function handleConfirmStart() {
    const payload = confirmPayload();
    setConfirmPayload(null);
    setConfirmMessage('');
    if (payload) launch(payload);
  }

  return (
    <>
      <Modal
        open={Boolean(props.open)}
        onClose={() => {
          if (!submitting() && props.onClose) props.onClose();
        }}
        title="Execute Flow"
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
              disabled={submitting() || !varsCheck().ok || !props.flow}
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
        <div class="flex flex-col gap-3">
          <Show when={props.flow?.name}>
            <div class="text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
              {props.flow.name}
            </div>
          </Show>

          {/* Host Picker */}
          <div class="flex flex-col gap-1.5">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                  Select Hosts
                </span>
                <span class="text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
                  ({selected().length} selected / {filteredHosts().length} shown)
                </span>
              </div>
              <Show when={domains().length > 0}>
                <select
                  class="input w-auto py-1 text-xs"
                  value={domainFilter()}
                  onChange={(e) => setDomainFilter(e.currentTarget.value)}
                >
                  <option value="">All domains</option>
                  <For each={domains()}>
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
                  placeholder="Search IP, hostname, tag..."
                  value={search()}
                  onInput={(e) => setSearch(e.currentTarget.value)}
                />
              </div>
              <button
                type="button"
                class="btn btn-sm"
                disabled={filteredHosts().length === 0}
                onClick={selectAllFiltered}
              >
                Select All
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={filteredHosts().length === 0}
                onClick={clearFiltered}
              >
                Clear
              </button>
            </div>

            <div
              class="max-h-44 overflow-y-auto rounded border p-1.5"
              style={{ 'border-color': 'var(--border)', 'background-color': 'var(--bg)' }}
            >
              <Show
                when={!loading()}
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
                  when={filteredHosts().length > 0}
                  fallback={
                    <div class="p-2 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                      {hosts().length === 0
                        ? 'No in-scope hosts in this project'
                        : 'No hosts match the filter'}
                    </div>
                  }
                >
                  <div class="flex flex-col gap-0.5">
                    <For each={filteredHosts()}>
                      {(h) => {
                        const checked = () => selectedSet().has(h.id);
                        const dom = () => hostDomain(h);
                        const tags = () => hostTags(h);
                        const hasIp = () => String(h.ip_address || '').trim().length > 0;
                        return (
                          <label class="flex cursor-pointer items-center justify-between gap-2 rounded px-1.5 py-1 text-xs hover:bg-[var(--surface-2)]">
                            <span class="flex min-w-0 items-center gap-2">
                              <input
                                type="checkbox"
                                checked={checked()}
                                onChange={() => toggleHost(h.id)}
                              />
                              <span class="truncate font-mono">{hostLabel(h)}</span>
                              <Show when={!hasIp()}>
                                <span class="text-[10px]" style={{ color: 'var(--warning)' }}>
                                  no IP
                                </span>
                              </Show>
                            </span>
                            <span class="flex shrink-0 items-center gap-1">
                              <Show when={dom()}>
                                <span
                                  class="rounded px-1.5 py-0 text-[10px]"
                                  style={{
                                    color: 'var(--purple)',
                                    'background-color': 'rgba(168, 85, 247, 0.14)',
                                  }}
                                >
                                  {dom()}
                                </span>
                              </Show>
                              <For each={tags().slice(0, 3)}>
                                {(t) => (
                                  <span
                                    class="rounded px-1 py-0 text-[10px]"
                                    style={{
                                      color: 'var(--text-muted)',
                                      'background-color': 'var(--surface-2)',
                                    }}
                                  >
                                    {t}
                                  </span>
                                )}
                              </For>
                            </span>
                          </label>
                        );
                      }}
                    </For>
                  </div>
                </Show>
              </Show>
            </div>
          </div>

          {/* Manual Targets */}
          <label class="flex flex-col gap-1">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
                Manual Targets (one per line)
              </span>
              <Show when={manualList().length > 0}>
                <span class="text-[11px]" style={{ color: 'var(--warning)' }}>
                  Overrides host picker ({manualList().length})
                </span>
              </Show>
            </div>
            <textarea
              class="input font-mono text-xs"
              rows={4}
              placeholder={'10.10.10.1\n10.10.10.2\nexample.com'}
              value={manual()}
              onInput={(e) => setManual(e.currentTarget.value)}
            />
          </label>

          {/* Variables (JSON) */}
          <label class="flex flex-col gap-1">
            <span class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
              Variables (JSON)
            </span>
            <textarea
              class="input font-mono text-xs"
              rows={3}
              placeholder="{}"
              value={varsText()}
              onInput={(e) => setVarsText(e.currentTarget.value)}
            />
            <Show when={!varsCheck().ok}>
              <span class="text-xs" style={{ color: 'var(--danger)' }}>
                {varsCheck().error}
              </span>
            </Show>
          </label>
        </div>
      </Modal>

      <Confirm
        open={confirmPayload() !== null}
        title="Run Against All Hosts"
        message={confirmMessage()}
        confirmLabel="Start Anyway"
        cancelLabel="Cancel"
        danger
        onConfirm={handleConfirmStart}
        onCancel={() => {
          setConfirmPayload(null);
          setConfirmMessage('');
        }}
      />
    </>
  );
}

export default FlowRunModal;
