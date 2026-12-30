import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { ChevronDown, ChevronRight, Loader2, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-solid';
import { adDomainsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { toast } from '../lib/toast.js';
import { copyText } from '../lib/clipboard.js';
import Confirm from './Confirm.jsx';

const TRUST_TYPES = [
  { value: '', label: 'None' },
  { value: 'parent', label: 'Parent (Forest Root)' },
  { value: 'child', label: 'Child Domain' },
  { value: 'forest_trust', label: 'Forest Trust' },
  { value: 'external', label: 'External Trust' },
  { value: 'shortcut', label: 'Shortcut Trust' },
];

const DNS_VARIABLE_KEYS = [
  'domain',
  'domain_short',
  'domain_tld',
  'pdcip',
  'pdcfqdn',
  'dcips',
  'dcfqdns',
];

function emptyForm() {
  return {
    name: '',
    netbios_name: '',
    dc_ip: '',
    dc_fqdn: '',
    trust_type: '',
    parent_domain_id: '',
    description: '',
  };
}

function formFromDomain(d) {
  return {
    name: d.name || '',
    netbios_name: d.netbios_name || '',
    dc_ip: d.dc_ip || '',
    dc_fqdn: d.dc_fqdn || '',
    trust_type: d.trust_type || '',
    parent_domain_id: d.parent_domain_id != null ? String(d.parent_domain_id) : '',
    description: d.description || '',
  };
}

function showsParent(trustType) {
  return trustType === 'child' || trustType === 'forest_trust' || trustType === 'external';
}

function trustLabel(trust) {
  return String(trust || '').replace('_', ' ');
}

function trustChipStyle(trust) {
  switch (trust) {
    case 'parent':
      return { color: 'var(--warning)', 'background-color': 'rgba(245, 158, 11, 0.14)' };
    case 'child':
      return { color: 'var(--accent)', 'background-color': 'rgba(59, 130, 246, 0.14)' };
    case 'forest_trust':
      return { color: 'var(--success)', 'background-color': 'rgba(16, 185, 129, 0.14)' };
    default:
      return { color: 'var(--text-muted)', 'background-color': 'var(--surface-2)' };
  }
}

function childrenText(n) {
  if (n <= 0) return '';
  return n === 1 ? '(1 child)' : `(${n} children)`;
}

function valueText(v) {
  if (typeof v === 'string') return v;
  if (v === null || v === undefined) return '';
  try {
    return JSON.stringify(v, null, 2);
  } catch {
    return String(v);
  }
}

function formToPayload(form, includeAutoImport, autoImport) {
  const opt = (s) => {
    const trimmed = String(s || '').trim();
    return trimmed === '' ? null : trimmed;
  };
  const trust = opt(form.trust_type);
  const parentId =
    showsParent(form.trust_type) && form.parent_domain_id !== ''
      ? Number(form.parent_domain_id)
      : null;

  const payload = {
    name: String(form.name || '').trim(),
    netbios_name: opt(form.netbios_name),
    dc_ip: opt(form.dc_ip),
    dc_fqdn: opt(form.dc_fqdn),
    trust_type: trust,
    parent_domain_id: Number.isFinite(parentId) ? parentId : null,
    description: opt(form.description),
  };
  if (includeAutoImport) {
    payload.auto_import = Boolean(autoImport);
  }
  return payload;
}

function DomainFormFields(props) {
  const parentOptions = () =>
    (props.allDomains || []).filter((d) => props.excludeId == null || d.id !== props.excludeId);

  return (
    <div class="flex flex-col gap-2">
      <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
        <label class="flex flex-col gap-1 text-xs">
          <span style={{ color: 'var(--text-muted)' }}>Domain Name *</span>
          <input
            type="text"
            class="input font-mono"
            placeholder="corp.local"
            value={props.form.name}
            ref={props.nameRef}
            onInput={(e) => props.onChange('name', e.currentTarget.value)}
          />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span style={{ color: 'var(--text-muted)' }}>NetBIOS Name</span>
          <input
            type="text"
            class="input font-mono"
            placeholder="CORP"
            value={props.form.netbios_name}
            onInput={(e) => props.onChange('netbios_name', e.currentTarget.value)}
          />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span style={{ color: 'var(--text-muted)' }}>DC IP Address</span>
          <input
            type="text"
            class="input font-mono"
            placeholder="10.0.0.5"
            value={props.form.dc_ip}
            onInput={(e) => props.onChange('dc_ip', e.currentTarget.value)}
          />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span style={{ color: 'var(--text-muted)' }}>DC FQDN</span>
          <input
            type="text"
            class="input font-mono"
            placeholder="dc01.corp.local"
            value={props.form.dc_fqdn}
            onInput={(e) => props.onChange('dc_fqdn', e.currentTarget.value)}
          />
        </label>
        <label class="flex flex-col gap-1 text-xs">
          <span style={{ color: 'var(--text-muted)' }}>Trust Type</span>
          <select
            class="input"
            value={props.form.trust_type}
            onChange={(e) => props.onChange('trust_type', e.currentTarget.value)}
          >
            <For each={TRUST_TYPES}>
              {(opt) => <option value={opt.value}>{opt.label}</option>}
            </For>
          </select>
        </label>
        <Show when={showsParent(props.form.trust_type)}>
          <label class="flex flex-col gap-1 text-xs">
            <span style={{ color: 'var(--text-muted)' }}>
              {props.excludeId != null ? 'Parent Domain' : 'Parent Domain (optional)'}
            </span>
            <select
              class="input"
              value={props.form.parent_domain_id}
              onChange={(e) => props.onChange('parent_domain_id', e.currentTarget.value)}
            >
              <option value="">None</option>
              <For each={parentOptions()}>
                {(d) => <option value={String(d.id)}>{d.name}</option>}
              </For>
            </select>
          </label>
        </Show>
      </div>
      <label class="flex flex-col gap-1 text-xs">
        <span style={{ color: 'var(--text-muted)' }}>Description (optional)</span>
        <input
          type="text"
          class="input"
          placeholder="Description (optional)"
          value={props.form.description}
          onInput={(e) => props.onChange('description', e.currentTarget.value)}
        />
      </label>
    </div>
  );
}

export function AdDomainsPanel(props) {
  const live = useLive();

  const [entries, setEntries] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [dnsText, setDnsText] = createSignal('');
  const [dnsSaved, setDnsSaved] = createSignal('');
  const [dnsSaving, setDnsSaving] = createSignal(false);
  const [dnsError, setDnsError] = createSignal('');

  const [adding, setAdding] = createSignal(false);
  const [draft, setDraft] = createSignal(emptyForm());
  const [autoImport, setAutoImport] = createSignal(true);
  const [creating, setCreating] = createSignal(false);

  const [expanded, setExpanded] = createSignal(new Set());
  const [editingId, setEditingId] = createSignal(null);
  const [editForm, setEditForm] = createSignal(emptyForm());
  const [savingEdit, setSavingEdit] = createSignal(false);

  const [resolvingId, setResolvingId] = createSignal(null);
  const [confirmDelete, setConfirmDelete] = createSignal(null);

  let addNameInput = null;
  let lastProjectId = null;
  let loadSeq = 0;

  const allDomains = createMemo(() => entries().map((e) => e.domain));
  const dnsDirty = createMemo(() => dnsText() !== dnsSaved());
  const hasDns = createMemo(() => dnsSaved().trim().length > 0);

  async function load(projectId) {
    if (projectId == null) return;
    const seq = ++loadSeq;
    setLoading(true);
    try {
      const res = await adDomainsApi.list(projectId);
      if (seq !== loadSeq) return;
      const list = Array.isArray(res?.domains) ? res.domains : [];
      setEntries(list);
      const saved = Array.isArray(res?.dns_servers) ? res.dns_servers.join(', ') : '';
      // Follow server value unless the operator has unsaved edits.
      if (dnsText() === dnsSaved()) {
        setDnsText(saved);
      }
      setDnsSaved(saved);
      setDnsError('');
    } catch (err) {
      if (seq !== loadSeq) return;
      toast.error(err?.message || 'Failed to load AD domains');
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  createEffect(() => {
    const pid = props.projectId;
    live.generation();
    if (pid !== lastProjectId) {
      lastProjectId = pid;
      setEntries([]);
      setDnsText('');
      setDnsSaved('');
      setDnsError('');
      setAdding(false);
      setDraft(emptyForm());
      setAutoImport(true);
      setExpanded(new Set());
      setEditingId(null);
      setEditForm(emptyForm());
      setResolvingId(null);
      setConfirmDelete(null);
    }
    if (pid != null) {
      load(pid);
    }
  });

  // F30: Escape closes open inline form when no modal handled it first (keeps add draft).
  function onKeyDown(e) {
    if (e.key !== 'Escape' || e.defaultPrevented || confirmDelete() !== null) return;
    if (adding() || editingId() !== null) {
      e.preventDefault();
      setAdding(false);
      setEditingId(null);
    }
  }

  createEffect(() => {
    window.addEventListener('keydown', onKeyDown);
    onCleanup(() => window.removeEventListener('keydown', onKeyDown));
  });

  function parentNameOf(domain) {
    if (domain.parent_domain_id == null) return null;
    const found = allDomains().find((d) => d.id === domain.parent_domain_id);
    return found ? found.name : null;
  }

  function childCountOf(id) {
    return allDomains().filter((d) => d.parent_domain_id === id).length;
  }

  function toggleExpanded(id) {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function openAdd() {
    setAdding(true);
    requestAnimationFrame(() => {
      if (addNameInput) addNameInput.focus();
    });
  }

  function updateDraft(field, value) {
    setDraft((prev) => ({ ...prev, [field]: value }));
  }

  function updateEditForm(field, value) {
    setEditForm((prev) => ({ ...prev, [field]: value }));
  }

  async function saveDns() {
    if (props.projectId == null || dnsSaving() || !dnsDirty()) return;
    setDnsSaving(true);
    setDnsError('');
    try {
      const res = await adDomainsApi.setDnsServers(props.projectId, dnsText());
      const servers = Array.isArray(res?.servers) ? res.servers : [];
      const saved = servers.join(', ');
      setDnsText(saved);
      setDnsSaved(saved);
      toast.info('DNS servers saved');
      await load(props.projectId);
    } catch (err) {
      const msg = err?.message || 'Failed to save DNS servers';
      setDnsError(msg);
      toast.error(msg);
    } finally {
      setDnsSaving(false);
    }
  }

  async function handleCreate() {
    const name = draft().name.trim();
    if (!name || creating()) return;
    setCreating(true);
    try {
      const payload = formToPayload(draft(), true, autoImport());
      const res = await adDomainsApi.create(props.projectId, payload);
      toast.info(`Domain "${name}" added`);
      setAdding(false);
      setDraft(emptyForm());
      setAutoImport(true);
      await load(props.projectId);
      if (hasDns() && res?.id != null) {
        runResolve(res.id, name);
      }
    } catch (err) {
      toast.error(err?.message || 'Failed to create domain');
    } finally {
      setCreating(false);
    }
  }

  function startEdit(domain) {
    setEditingId(domain.id);
    setEditForm(formFromDomain(domain));
  }

  async function handleSaveEdit(id) {
    if (savingEdit()) return;
    const name = editForm().name.trim();
    if (!name) {
      toast.error('Domain name is required');
      return;
    }
    setSavingEdit(true);
    try {
      await adDomainsApi.update(id, formToPayload(editForm(), false, false));
      toast.info('Domain updated');
      setEditingId(null);
      await load(props.projectId);
    } catch (err) {
      toast.error(err?.message || 'Failed to update domain');
    } finally {
      setSavingEdit(false);
    }
  }

  async function runResolve(id, name) {
    if (resolvingId() !== null) return;
    setResolvingId(id);
    try {
      const res = await adDomainsApi.resolve(id);
      if (res?.ok) {
        toast.info(`DNS: ${res.summary || `Resolved ${name}`}`);
        setExpanded((prev) => {
          const next = new Set(prev);
          next.add(id);
          return next;
        });
        await load(props.projectId);
      } else {
        toast.error(`DNS lookup failed: ${res?.summary || name}`);
      }
    } catch (err) {
      toast.error(err?.message || `DNS lookup failed for ${name}`);
    } finally {
      setResolvingId(null);
    }
  }

  async function handleConfirmDelete() {
    const target = confirmDelete();
    setConfirmDelete(null);
    if (!target) return;
    try {
      await adDomainsApi.delete(target.id);
      toast.info('Domain deleted');
      setExpanded((prev) => {
        const next = new Set(prev);
        next.delete(target.id);
        return next;
      });
      if (editingId() === target.id) setEditingId(null);
      await load(props.projectId);
    } catch (err) {
      toast.error(err?.message || 'Failed to delete domain');
    }
  }

  function domainDnsVars(entry) {
    const vars = Array.isArray(entry?.variables) ? entry.variables : [];
    const out = [];
    for (const key of DNS_VARIABLE_KEYS) {
      const match = vars.find((v) => v.key === key && v.host_id == null);
      if (match) {
        const val = valueText(match.value);
        if (val) out.push({ key, value: val });
      }
    }
    // Also surface any extra domain-scoped variables not in the DNS list.
    for (const v of vars) {
      if (v.host_id == null && !DNS_VARIABLE_KEYS.includes(v.key)) {
        const val = valueText(v.value);
        if (val) out.push({ key: v.key, value: val });
      }
    }
    return out;
  }

  async function handleCopyPlaceholder(key) {
    const ph = `{${key}}`;
    try {
      await copyText(ph);
      toast.info(`Copied ${ph}`);
    } catch {
      toast.error('Failed to copy to clipboard');
    }
  }

  return (
    <div class="flex flex-col gap-3">
      {/* Header */}
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-baseline gap-2">
          <h2 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
            AD Domains
          </h2>
          <span class="tabular-nums text-xs" style={{ color: 'var(--text-muted)' }}>
            ({entries().length})
          </span>
          <Show when={loading()}>
            <Loader2 class="h-3.5 w-3.5 animate-spin" style={{ color: 'var(--text-muted)' }} />
          </Show>
        </div>

        <button type="button" class="btn btn-primary btn-sm" onClick={openAdd}>
          <Plus class="h-3.5 w-3.5" />
          <span>Add Domain</span>
        </button>
      </div>

      {/* Inline project DNS servers row */}
      <div class="flex flex-col gap-1">
        <div class="flex flex-wrap items-center gap-2">
          <label for="project-dns-servers" class="text-xs font-medium" style={{ color: 'var(--text)' }}>
            DNS Servers
          </label>
          <input
            id="project-dns-servers"
            type="text"
            class="input font-mono w-64 max-w-full"
            placeholder="e.g., 10.0.0.53, 10.0.0.54"
            value={dnsText()}
            onInput={(e) => {
              setDnsText(e.currentTarget.value);
              if (dnsError()) setDnsError('');
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && dnsDirty()) {
                e.preventDefault();
                saveDns();
              }
            }}
          />
          <button
            type="button"
            class="btn btn-sm"
            disabled={!dnsDirty() || dnsSaving()}
            onClick={saveDns}
          >
            <Show when={dnsSaving()}>
              <Loader2 class="h-3.5 w-3.5 animate-spin" />
            </Show>
            <span>Save DNS</span>
          </button>
          <span
            class="font-mono text-xs"
            style={{ color: 'var(--text-muted)' }}
            title="Available in commands as {dns_servers}"
          >
            {'{dns_servers}'}
          </span>
        </div>
        <Show when={dnsError()}>
          <p class="text-xs" style={{ color: 'var(--danger)' }}>
            {dnsError()}
          </p>
        </Show>
      </div>

      {/* Collapsible inline Add Domain form */}
      <Show when={adding()}>
        <div class="card flex flex-col gap-3 p-3" style={{ 'background-color': 'var(--surface)' }}>
          <div class="text-xs font-semibold" style={{ color: 'var(--text)' }}>
            New AD Domain
          </div>
          <DomainFormFields
            form={draft()}
            allDomains={allDomains()}
            excludeId={null}
            nameRef={(el) => {
              addNameInput = el;
            }}
            onChange={updateDraft}
          />
          <label class="flex cursor-pointer items-center gap-2 text-xs" style={{ color: 'var(--text)' }}>
            <input
              type="checkbox"
              checked={autoImport()}
              onChange={(e) => setAutoImport(e.currentTarget.checked)}
            />
            <span>Auto-import domain templates</span>
          </label>
          <div class="flex items-center gap-2">
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={!draft().name.trim() || creating()}
              onClick={handleCreate}
            >
              <Show when={creating()}>
                <Loader2 class="h-3.5 w-3.5 animate-spin" />
              </Show>
              <span>Create</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              disabled={creating()}
              onClick={() => {
                setAdding(false);
                setDraft(emptyForm());
                setAutoImport(true);
              }}
            >
              Cancel
            </button>
          </div>
        </div>
      </Show>

      {/* Empty state */}
      <Show when={entries().length === 0 && !adding() && !loading()}>
        <div
          class="card py-8 text-center text-xs"
          style={{ color: 'var(--text-muted)', 'background-color': 'var(--surface)' }}
        >
          No AD domains configured. Add domains to scope variables and checklists per domain.
        </div>
      </Show>

      {/* Expandable domain cards */}
      <div class="flex flex-col gap-2">
        <For each={entries()}>
          {(entry) => {
            const d = () => entry.domain;
            const isExpanded = () => expanded().has(d().id);
            const isEditing = () => editingId() === d().id;
            const isResolving = () => resolvingId() === d().id;
            const pName = () => parentNameOf(d());
            const cCount = () => childCountOf(d().id);
            const previewVars = () => domainDnsVars(entry);

            return (
              <div class="card overflow-hidden" style={{ 'background-color': 'var(--surface)' }}>
                {/* Card header */}
                <div class="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
                  <div class="flex min-w-0 flex-wrap items-center gap-2">
                    <button
                      type="button"
                      class="btn btn-ghost btn-sm p-0.5"
                      aria-label={isExpanded() ? 'Collapse domain' : 'Expand domain'}
                      onClick={() => toggleExpanded(d().id)}
                    >
                      <Show when={isExpanded()} fallback={<ChevronRight class="h-4 w-4" />}>
                        <ChevronDown class="h-4 w-4" />
                      </Show>
                    </button>
                    <button
                      type="button"
                      class="truncate text-left text-sm font-semibold hover:underline"
                      style={{ color: 'var(--text)' }}
                      onClick={() => toggleExpanded(d().id)}
                    >
                      {d().name}
                    </button>
                    <Show when={d().netbios_name}>
                      <span
                        class="rounded px-1.5 py-0.5 font-mono text-[11px]"
                        style={{
                          color: 'var(--text-muted)',
                          'background-color': 'var(--surface-2)',
                        }}
                      >
                        {d().netbios_name}
                      </span>
                    </Show>
                    <Show when={d().trust_type}>
                      <span
                        class="rounded px-1.5 py-0.5 text-[11px] font-medium"
                        style={trustChipStyle(d().trust_type)}
                      >
                        {trustLabel(d().trust_type)}
                      </span>
                    </Show>
                    <Show when={pName()}>
                      <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                        -&gt; {pName()}
                      </span>
                    </Show>
                    <Show when={cCount() > 0}>
                      <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                        {childrenText(cCount())}
                      </span>
                    </Show>
                  </div>

                  <div class="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      class="btn btn-sm"
                      disabled={!hasDns() || resolvingId() !== null}
                      title={
                        hasDns()
                          ? 'Look up PDC and DCs via DNS/CLDAP on the project DNS servers'
                          : 'Set DNS servers above first'
                      }
                      onClick={() => runResolve(d().id, d().name)}
                    >
                      <Show
                        when={isResolving()}
                        fallback={<RefreshCw class="h-3.5 w-3.5" />}
                      >
                        <Loader2 class="h-3.5 w-3.5 animate-spin" />
                      </Show>
                      <span>Resolve DNS/CLDAP</span>
                    </button>
                    <button
                      type="button"
                      class="btn btn-sm"
                      onClick={() => startEdit(d())}
                    >
                      <Pencil class="h-3.5 w-3.5" />
                      <span>Edit</span>
                    </button>
                    <button
                      type="button"
                      class="btn btn-sm"
                      style={{ color: 'var(--danger)' }}
                      onClick={() => setConfirmDelete({ id: d().id, name: d().name })}
                    >
                      <Trash2 class="h-3.5 w-3.5" />
                      <span>Delete</span>
                    </button>
                  </div>
                </div>

                {/* Expanded details (when not editing) */}
                <Show when={isExpanded() && !isEditing()}>
                  <div
                    class="flex flex-col gap-2 border-t px-3 py-2.5 text-xs"
                    style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
                  >
                    <div class="grid grid-cols-1 gap-x-6 gap-y-1 sm:grid-cols-2">
                      <div class="flex items-center gap-2">
                        <span style={{ color: 'var(--text-muted)' }}>DC IP:</span>
                        <span class="font-mono">{d().dc_ip || '\u2014'}</span>
                      </div>
                      <div class="flex items-center gap-2">
                        <span style={{ color: 'var(--text-muted)' }}>DC FQDN:</span>
                        <span class="font-mono">{d().dc_fqdn || '\u2014'}</span>
                      </div>
                    </div>
                    <Show when={d().description}>
                      <div class="flex items-start gap-2">
                        <span class="shrink-0" style={{ color: 'var(--text-muted)' }}>
                          Description:
                        </span>
                        <span style={{ color: 'var(--text)' }}>{d().description}</span>
                      </div>
                    </Show>

                    <div class="pt-1">
                      <Show
                        when={previewVars().length > 0}
                        fallback={
                          <span style={{ color: 'var(--text-muted)' }}>
                            Not looked up yet: set the DNS servers and press Resolve DNS/CLDAP.
                          </span>
                        }
                      >
                        <div class="mb-1" style={{ color: 'var(--text-muted)' }}>
                          {entries().length === 1
                            ? 'Use in commands (also project-wide while this is the only domain):'
                            : "Use in commands of this domain's checklists and flows:"}
                        </div>
                        <div class="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1">
                          <For each={previewVars()}>
                            {(v) => (
                              <>
                                <button
                                  type="button"
                                  class="cursor-pointer text-left font-mono hover:underline"
                                  style={{ color: 'var(--accent)' }}
                                  title="Click to copy placeholder"
                                  onClick={() => handleCopyPlaceholder(v.key)}
                                >
                                  {`{${v.key}}`}
                                </button>
                                <span
                                  class="truncate font-mono"
                                  style={{ color: 'var(--text)' }}
                                  title={v.value}
                                >
                                  {v.value}
                                </span>
                              </>
                            )}
                          </For>
                        </div>
                      </Show>
                    </div>
                  </div>
                </Show>

                {/* Inline edit form */}
                <Show when={isEditing()}>
                  <div
                    class="flex flex-col gap-3 border-t px-3 py-2.5"
                    style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
                  >
                    <DomainFormFields
                      form={editForm()}
                      allDomains={allDomains()}
                      excludeId={d().id}
                      onChange={updateEditForm}
                    />
                    <div class="flex items-center gap-2">
                      <button
                        type="button"
                        class="btn btn-primary btn-sm"
                        disabled={savingEdit() || !editForm().name.trim()}
                        onClick={() => handleSaveEdit(d().id)}
                      >
                        <Show when={savingEdit()}>
                          <Loader2 class="h-3.5 w-3.5 animate-spin" />
                        </Show>
                        <span>Save</span>
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm"
                        disabled={savingEdit()}
                        onClick={() => setEditingId(null)}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </div>

      <Confirm
        open={confirmDelete() !== null}
        title="Delete AD Domain"
        message={
          confirmDelete()
            ? `Delete domain "${confirmDelete().name}"? Domain-scoped variables will be deleted, and checklist groups and flows linked to this domain will be unlinked.`
            : ''
        }
        confirmLabel="Delete"
        danger
        onConfirm={handleConfirmDelete}
        onCancel={() => setConfirmDelete(null)}
      />
    </div>
  );
}

export default AdDomainsPanel;
