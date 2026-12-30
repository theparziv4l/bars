import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { ChevronRight, Download, Plus, Trash2, Upload, X } from 'lucide-solid';
import { projectsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import Modal from '../components/Modal.jsx';
import Confirm from '../components/Confirm.jsx';
import StatusBadge from '../components/StatusBadge.jsx';

const IPV4_RE = /^(?:0|[1-9]\d{0,2})(?:\.(?:0|[1-9]\d{0,2})){3}$/;

function isIpAddr(token) {
  if (IPV4_RE.test(token)) {
    return token.split('.').every((oct) => Number(oct) <= 255);
  }
  if (token.includes(':')) {
    try {
      const u = new URL(`http://[${token}]`);
      return u.hostname.startsWith('[') && u.hostname.endsWith(']');
    } catch {
      return false;
    }
  }
  return false;
}

function parseDnsServers(text) {
  const out = [];
  const parts = String(text || '')
    .split(/[,\s]+/)
    .filter(Boolean);
  for (const s of parts) {
    if (!isIpAddr(s)) {
      return { ok: false, error: `not an IP address: ${s}`, servers: [] };
    }
    if (!out.includes(s)) out.push(s);
  }
  return { ok: true, error: null, servers: out };
}

function exportFileName(projectName) {
  const safe =
    String(projectName || '')
      .replace(/[^A-Za-z0-9_-]+/g, '_')
      .replace(/^_+|_+$/g, '') || 'unnamed_project';
  const date = new Date().toISOString().slice(0, 10);
  return `${safe}_${date}.rustabars.json`;
}

function importMessage(name, warnings) {
  const list = Array.isArray(warnings) ? warnings : [];
  if (list.length === 0) return `Imported project ${name}`;
  if (list.length === 1) return `Imported project ${name} (1 warning: ${list[0]})`;
  return `Imported project ${name} (${list.length} warnings, first: ${list[0]})`;
}

function progressLabel(progress) {
  const n = Number(progress);
  return `${Math.round(Number.isFinite(n) ? n : 0)}%`;
}

function progressPct(progress) {
  const n = Number(progress);
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(100, n));
}

function Spinner(props) {
  const size = () => props.size || 'h-4 w-4';
  return (
    <span
      class={`inline-block animate-spin rounded-full border-2 border-current border-t-transparent ${size()}`}
      aria-hidden="true"
    />
  );
}

export function DashboardScreen() {
  const live = useLive();

  const [projects, setProjects] = createSignal([]);
  const [loaded, setLoaded] = createSignal(false);
  const [jobBusy, setJobBusy] = createSignal(false);

  // New Project modal state
  const [modalOpen, setModalOpen] = createSignal(false);
  const [formName, setFormName] = createSignal('');
  const [formDesc, setFormDesc] = createSignal('');
  const [formDomains, setFormDomains] = createSignal([]);
  const [formDomainInput, setFormDomainInput] = createSignal('');
  const [formDns, setFormDns] = createSignal('');
  const [creating, setCreating] = createSignal(false);

  // Delete confirm state: { id, name } | null
  const [pendingDelete, setPendingDelete] = createSignal(null);
  const [deleting, setDeleting] = createSignal(false);

  let fileInputRef;
  let domainInputRef;
  let loadSeq = 0;

  async function loadProjects() {
    const seq = ++loadSeq;
    try {
      const list = await projectsApi.list();
      if (seq !== loadSeq) return;
      setProjects(Array.isArray(list) ? list : []);
    } catch (err) {
      if (seq !== loadSeq) return;
      toast.error(err?.message || 'Failed to load projects');
    } finally {
      if (seq === loadSeq) setLoaded(true);
    }
  }

  // Initial load + live reload whenever ws generation advances
  createEffect(() => {
    live.generation();
    loadProjects();
  });

  // Stat counts: pending counts `planning` only; paused & archived count in total.
  const stats = createMemo(() => {
    const list = projects();
    let active = 0;
    let completed = 0;
    let pending = 0;
    for (const item of list) {
      const s = String(item?.project?.status || '').toLowerCase();
      if (s === 'active') active++;
      else if (s === 'completed') completed++;
      else if (s === 'planning') pending++;
    }
    return [
      { label: 'Total Projects', value: list.length, color: 'var(--accent)' },
      { label: 'Active', value: active, color: 'var(--success)' },
      { label: 'Completed', value: completed, color: '#3b82f6' },
      { label: 'Pending', value: pending, color: 'var(--warning)' },
    ];
  });

  const dnsValidation = createMemo(() => parseDnsServers(formDns()));
  const canCreate = createMemo(
    () => !creating() && formName().trim().length > 0 && dnsValidation().ok
  );

  function resetForm() {
    setFormName('');
    setFormDesc('');
    setFormDomains([]);
    setFormDomainInput('');
    setFormDns('');
  }

  function openNewModal() {
    resetForm();
    setModalOpen(true);
  }

  function closeNewModal() {
    if (creating()) return;
    setModalOpen(false);
    resetForm();
  }

  function addDomainChip(raw) {
    const d = String(raw ?? formDomainInput()).trim();
    if (d) {
      setFormDomains((prev) => (prev.includes(d) ? prev : [...prev, d]));
    }
    setFormDomainInput('');
  }

  function handleDomainInput(e) {
    const val = e.currentTarget.value;
    if (val.includes(',')) {
      const parts = val.split(',');
      const rest = parts.pop() || '';
      for (const part of parts) {
        addDomainChip(part);
      }
      setFormDomainInput(rest);
    } else {
      setFormDomainInput(val);
    }
  }

  function handleDomainKeyDown(e) {
    if (e.key === 'Enter') {
      e.preventDefault();
      e.stopPropagation();
      addDomainChip();
      domainInputRef?.focus();
    }
  }

  function removeDomainChip(domain) {
    setFormDomains((prev) => prev.filter((d) => d !== domain));
  }

  async function handleCreateSubmit(e) {
    if (e) e.preventDefault();
    if (!canCreate()) return;

    // F30: include typed-but-unsubmitted domain text on submit, deduped against chips.
    const domains = [...formDomains()];
    const typed = formDomainInput().trim();
    if (typed && !domains.includes(typed)) {
      domains.push(typed);
    }

    const dnsText = formDns().trim();
    const payload = {
      name: formName().trim(),
      description: formDesc(),
      domains,
      ...(dnsText ? { dns_servers: dnsText } : {}),
    };

    setCreating(true);
    try {
      const res = await projectsApi.create(payload);
      setModalOpen(false);
      resetForm();
      toast.info('Project created successfully');
      const dnsResults = Array.isArray(res?.dns_results) ? res.dns_results : [];
      for (const r of dnsResults) {
        if (r?.ok) {
          toast.info(`DNS: ${r.message}`);
        } else {
          toast.error(`DNS lookup failed for ${r?.message || 'domain'}`);
        }
      }
      await loadProjects();
    } catch (err) {
      toast.error(`Failed to create project: ${err?.message || 'unknown error'}`);
    } finally {
      setCreating(false);
    }
  }

  async function handleExport(e, summary) {
    e.stopPropagation();
    if (jobBusy()) return;
    const p = summary.project;
    setJobBusy(true);
    try {
      const filename = await projectsApi.exportProject(p.id, exportFileName(p.name));
      toast.info(`Exported project ${p.name} as ${filename}`);
    } catch (err) {
      toast.error(`Failed to export project: ${err?.message || 'unknown error'}`);
    } finally {
      setJobBusy(false);
    }
  }

  function triggerImport() {
    if (jobBusy()) return;
    if (fileInputRef) {
      fileInputRef.value = '';
      fileInputRef.click();
    }
  }

  async function handleImportFile(e) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = '';
    if (!file || jobBusy()) return;

    setJobBusy(true);
    try {
      const text = await file.text();
      let doc;
      try {
        doc = JSON.parse(text);
      } catch {
        throw new Error('Selected file is not valid JSON');
      }
      const report = await projectsApi.importProject(doc);
      toast.info(importMessage(report?.project_name || file.name, report?.warnings));
      await loadProjects();
    } catch (err) {
      toast.error(`Failed to import project: ${err?.message || 'unknown error'}`);
    } finally {
      setJobBusy(false);
    }
  }

  function requestDelete(e, summary) {
    e.stopPropagation();
    setPendingDelete({ id: summary.project.id, name: summary.project.name });
  }

  async function confirmDelete() {
    const target = pendingDelete();
    if (!target || deleting()) return;
    setDeleting(true);
    try {
      await projectsApi.delete(target.id);
      setPendingDelete(null);
      toast.info('Project deleted');
      await loadProjects();
    } catch (err) {
      setPendingDelete(null);
      toast.error(`Failed to delete project: ${err?.message || 'unknown error'}`);
    } finally {
      setDeleting(false);
    }
  }

  return (
    <div class="mx-auto flex w-full max-w-7xl flex-col gap-4">
      {/* Hidden file input for project import */}
      <input
        ref={(el) => (fileInputRef = el)}
        type="file"
        accept=".json"
        class="hidden"
        onChange={handleImportFile}
      />

      {/* Header */}
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h1 class="text-xl font-semibold tracking-tight" style={{ color: 'var(--text)' }}>
            Projects
          </h1>
          <p class="truncate text-xs" style={{ color: 'var(--text-muted)' }}>
            Manage your penetration testing engagements
          </p>
        </div>

        <div class="flex shrink-0 items-center gap-2">
          <Show when={jobBusy()}>
            <Spinner size="h-4 w-4 text-[var(--accent)]" />
          </Show>
          <button
            type="button"
            class="btn"
            disabled={jobBusy()}
            onClick={triggerImport}
          >
            <Upload class="h-3.5 w-3.5" />
            <span>Import Project</span>
          </button>
          <button
            type="button"
            class="btn btn-primary"
            onClick={openNewModal}
          >
            <Plus class="h-3.5 w-3.5" />
            <span>New Project</span>
          </button>
        </div>
      </div>

      {/* Loading / Content */}
      <Show
        when={loaded()}
        fallback={
          <div class="flex items-center justify-center py-16" style={{ color: 'var(--text-muted)' }}>
            <Spinner size="h-6 w-6" />
          </div>
        }
      >
        {/* 4 Stat cards */}
        <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
          <For each={stats()}>
            {(card) => (
              <div class="card flex items-center justify-between px-4 py-3">
                <div class="min-w-0">
                  <div class="truncate text-xs" style={{ color: 'var(--text-muted)' }}>
                    {card.label}
                  </div>
                  <div
                    class="tabular-nums mt-0.5 text-2xl font-semibold leading-tight"
                    style={{ color: 'var(--text)' }}
                  >
                    {card.value}
                  </div>
                </div>
                <span
                  class="flex h-7 w-7 shrink-0 items-center justify-center rounded-md"
                  style={{ 'background-color': `color-mix(in srgb, ${card.color} 20%, transparent)` }}
                  aria-hidden="true"
                >
                  <span
                    class="h-2.5 w-2.5 rounded-full"
                    style={{ 'background-color': card.color }}
                  />
                </span>
              </div>
            )}
          </For>
        </div>

        {/* Empty state or responsive grid of ALL projects (no 20 cap) */}
        <Show
          when={projects().length > 0}
          fallback={
            <div class="card flex flex-col items-center justify-center px-6 py-12 text-center">
              <h2 class="text-base font-semibold" style={{ color: 'var(--text)' }}>
                No projects yet
              </h2>
              <p class="mt-1 text-sm" style={{ color: 'var(--text-muted)' }}>
                Create your first penetration testing project
              </p>
              <button
                type="button"
                class="btn btn-primary mt-4"
                onClick={openNewModal}
              >
                <Plus class="h-3.5 w-3.5" />
                <span>Create Project</span>
              </button>
            </div>
          }
        >
          <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3">
            <For each={projects()}>
              {(summary) => (
                <div
                  role="link"
                  tabIndex={0}
                  onClick={() => navigate(`/project/${summary.project.id}`)}
                  onKeyDown={(e) => {
                    if (e.target !== e.currentTarget) return;
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      navigate(`/project/${summary.project.id}`);
                    }
                  }}
                  class="card group flex cursor-pointer flex-col gap-2.5 p-3.5 text-left transition-colors hover:border-[var(--accent)] focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-[var(--accent)]"
                >
                  {/* Top row: Name + StatusBadge | Export + Delete */}
                  <div class="flex items-start justify-between gap-2">
                    <div class="flex min-w-0 flex-col items-start gap-1">
                      <span class="truncate text-sm font-semibold group-hover:text-[var(--accent)]" style={{ color: 'var(--text)' }}>
                        {summary.project.name}
                      </span>
                      <StatusBadge status={summary.project.status} size="xs" />
                    </div>
                    <div class="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        class="btn btn-ghost btn-sm px-1.5 py-0.5 text-xs"
                        disabled={jobBusy()}
                        title="Export project JSON"
                        onClick={(e) => handleExport(e, summary)}
                      >
                        <Download class="h-3 w-3" />
                        <span>Export</span>
                      </button>
                      <button
                        type="button"
                        class="btn btn-ghost btn-sm px-1.5 py-0.5 text-xs text-red-600 hover:bg-red-500/10 dark:text-red-400"
                        title="Delete project"
                        onClick={(e) => requestDelete(e, summary)}
                      >
                        <Trash2 class="h-3 w-3" />
                        <span>Delete</span>
                      </button>
                    </div>
                  </div>

                  {/* Description (2-line clamp) */}
                  <Show
                    when={summary.project.description}
                    fallback={
                      <p class="line-clamp-2 min-h-[2.4em] text-xs italic" style={{ color: 'var(--text-muted)' }}>
                        No description
                      </p>
                    }
                  >
                    <p class="line-clamp-2 min-h-[2.4em] text-xs" style={{ color: 'var(--text-muted)' }}>
                      {summary.project.description}
                    </p>
                  </Show>

                  {/* Progress bar */}
                  <div class="mt-auto flex flex-col gap-1 pt-1">
                    <div class="flex items-center justify-between text-xs" style={{ color: 'var(--text-muted)' }}>
                      <span>Progress</span>
                      <span class="tabular-nums">{progressLabel(summary.progress)}</span>
                    </div>
                    <div
                      class="h-1.5 w-full overflow-hidden rounded-sm"
                      style={{ 'background-color': 'var(--surface-2)' }}
                    >
                      <div
                        class="h-full rounded-sm transition-[width] duration-200"
                        style={{
                          width: `${progressPct(summary.progress)}%`,
                          'background-color': 'var(--accent)',
                        }}
                      />
                    </div>
                  </div>

                  {/* Footer: host count + chevron */}
                  <div
                    class="flex items-center justify-between border-t pt-2 text-xs"
                    style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                  >
                    <span class="tabular-nums">{summary.host_count} hosts</span>
                    <ChevronRight class="h-3.5 w-3.5 transition-transform group-hover:translate-x-0.5 group-hover:text-[var(--accent)]" />
                  </div>
                </div>
              )}
            </For>
          </div>
        </Show>
      </Show>

      {/* New Project Modal */}
      <Modal
        open={modalOpen()}
        onClose={creating() ? undefined : closeNewModal}
        title="Create New Project"
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={creating()}
              onClick={closeNewModal}
            >
              Cancel
            </button>
            <button
              type="submit"
              form="new-project-form"
              class="btn btn-primary btn-sm"
              disabled={!canCreate()}
            >
              <Show when={creating()}>
                <Spinner size="h-3.5 w-3.5" />
              </Show>
              <span>Create Project</span>
            </button>
          </>
        }
      >
        <form id="new-project-form" class="flex flex-col gap-3" onSubmit={handleCreateSubmit}>
          <div class="flex flex-col gap-1">
            <label for="np-name" class="text-xs font-medium" style={{ color: 'var(--text)' }}>
              Project Name <span class="text-red-500">*</span>
            </label>
            <input
              id="np-name"
              type="text"
              class="input"
              placeholder="e.g., Client ABC Pentest"
              required
              disabled={creating()}
              value={formName()}
              onInput={(e) => setFormName(e.currentTarget.value)}
            />
          </div>

          <div class="flex flex-col gap-1">
            <label for="np-desc" class="text-xs font-medium" style={{ color: 'var(--text)' }}>
              Description
            </label>
            <textarea
              id="np-desc"
              rows={4}
              class="input resize-y"
              placeholder="Brief description of the engagement..."
              disabled={creating()}
              value={formDesc()}
              onInput={(e) => setFormDesc(e.currentTarget.value)}
            />
          </div>

          <div class="flex flex-col gap-1">
            <label for="np-domain" class="text-xs font-medium" style={{ color: 'var(--text)' }}>
              AD Domains
            </label>
            <div class="flex gap-1.5">
              <input
                ref={(el) => (domainInputRef = el)}
                id="np-domain"
                type="text"
                class="input flex-1"
                placeholder="e.g., corp.local"
                disabled={creating()}
                value={formDomainInput()}
                onInput={handleDomainInput}
                onKeyDown={handleDomainKeyDown}
              />
              <button
                type="button"
                class="btn shrink-0 px-2.5"
                disabled={creating() || !formDomainInput().trim()}
                title="Add domain"
                onClick={() => addDomainChip()}
              >
                <Plus class="h-3.5 w-3.5" />
              </button>
            </div>
            <Show when={formDomains().length > 0}>
              <div class="mt-1 flex flex-wrap gap-1.5">
                <For each={formDomains()}>
                  {(domain) => (
                    <span class="inline-flex items-center gap-1 rounded border border-purple-500/40 bg-purple-500/15 px-2 py-0.5 text-xs text-purple-700 dark:border-purple-400/50 dark:bg-purple-950 dark:text-purple-200">
                      <span>{domain}</span>
                      <button
                        type="button"
                        class="rounded hover:bg-purple-500/20 disabled:opacity-50"
                        disabled={creating()}
                        aria-label={`Remove ${domain}`}
                        onClick={() => removeDomainChip(domain)}
                      >
                        <X class="h-3 w-3" />
                      </button>
                    </span>
                  )}
                </For>
              </div>
            </Show>
            <p class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
              Default library templates will be auto-imported for each domain
            </p>
          </div>

          <div class="flex flex-col gap-1">
            <label for="np-dns" class="text-xs font-medium" style={{ color: 'var(--text)' }}>
              DNS Servers
            </label>
            <input
              id="np-dns"
              type="text"
              class="input font-mono text-xs"
              placeholder="e.g., 10.0.0.53, 10.0.0.54"
              disabled={creating()}
              value={formDns()}
              onInput={(e) => setFormDns(e.currentTarget.value)}
            />
            <Show
              when={dnsValidation().ok}
              fallback={
                <p class="text-[11px] text-red-600 dark:text-red-400">
                  {dnsValidation().error}
                </p>
              }
            >
              <Show when={dnsValidation().servers.length > 0}>
                <p class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                  Each domain's PDC and DCs are looked up here ({'{pdcip}'}, {'{pdcfqdn}'}, ...)
                </p>
              </Show>
            </Show>
          </div>
        </form>
      </Modal>

      {/* Delete Project Confirm */}
      <Confirm
        open={pendingDelete() !== null}
        title="Delete Project"
        message={`Delete project "${pendingDelete()?.name || ''}"? This cannot be undone.`}
        confirmLabel="Delete"
        danger
        onConfirm={confirmDelete}
        onCancel={() => {
          if (!deleting()) setPendingDelete(null);
        }}
      />
    </div>
  );
}

export default DashboardScreen;
