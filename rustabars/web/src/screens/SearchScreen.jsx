import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { Search as SearchIcon } from 'lucide-solid';
import { projectsApi, searchApi } from '../lib/api';
import { useLive } from '../lib/ws';
import { navigate } from '../lib/router';
import { toast } from '../lib/toast';

const LIMIT = 500;
const SHOWN_MATCHES = 3;
const SCOPES = [
  { key: 'logs', label: 'Logs' },
  { key: 'files', label: 'Files' },
  { key: 'hosts', label: 'Hosts' },
];

function escapeRegex(str) {
  return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function buildHighlighter(query, isRegex) {
  if (!query) return null;
  try {
    const pat = isRegex ? query : escapeRegex(query);
    return new RegExp(pat, 'gim');
  } catch {
    return null;
  }
}

function splitSegments(text, hl) {
  const src = String(text ?? '');
  if (!hl || !src) return [{ text: src, hit: false }];
  const re = new RegExp(hl.source, hl.flags);
  const out = [];
  let at = 0;
  let m;
  while ((m = re.exec(src)) !== null) {
    if (m[0].length === 0) {
      re.lastIndex += 1;
      continue;
    }
    if (m.index > at) {
      out.push({ text: src.slice(at, m.index), hit: false });
    }
    out.push({ text: m[0], hit: true });
    at = m.index + m[0].length;
  }
  if (at < src.length) {
    out.push({ text: src.slice(at), hit: false });
  }
  return out.length > 0 ? out : [{ text: src, hit: false }];
}

function projectEntry(summary) {
  const id = summary?.project?.id ?? summary?.id;
  const name = summary?.project?.name ?? summary?.name ?? `Project #${id}`;
  return { id, name };
}

function hostLabel(h) {
  if (h?.hostname) return h.hostname;
  if (h?.fqdn) return h.fqdn;
  if (h?.ip_address) return h.ip_address;
  return `Host #${h?.id}`;
}

function hostIpSuffix(h) {
  if (h?.hostname && h?.ip_address) return h.ip_address;
  return null;
}

function filePathLabel(f) {
  return `/${f.share_name ?? ''}${f.path ?? ''}`;
}

export default function SearchScreen() {
  const live = useLive();

  const [projects, setProjects] = createSignal([]);
  const [projectId, setProjectId] = createSignal('');
  const [scopes, setScopes] = createSignal({ logs: true, files: true, hosts: true });
  const [query, setQuery] = createSignal('');
  const [regex, setRegex] = createSignal(false);
  const [loading, setLoading] = createSignal(false);
  const [results, setResults] = createSignal(null);
  const [submitted, setSubmitted] = createSignal({ query: '', regex: false });
  const [expanded, setExpanded] = createSignal(new Set());

  const highlighter = createMemo(() => buildHighlighter(submitted().query, submitted().regex));

  let projectsReqId = 0;
  async function loadProjects() {
    const req = ++projectsReqId;
    try {
      const list = await projectsApi.list();
      if (req !== projectsReqId) return;
      const items = Array.isArray(list) ? list.map(projectEntry).filter((p) => p.id != null) : [];
      setProjects(items);
      const cur = projectId();
      if (cur !== '' && !items.some((p) => String(p.id) === String(cur))) {
        setProjectId('');
        setResults(null);
        setExpanded(new Set());
      }
    } catch (err) {
      if (req === projectsReqId) {
        toast.error(err.message || 'Failed to load projects');
      }
    }
  }

  createEffect(() => {
    live.generation();
    loadProjects();
  });

  function toggleScope(key) {
    setScopes((prev) => ({ ...prev, [key]: !prev[key] }));
  }

  function toggleExpanded(execId) {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(execId)) next.delete(execId);
      else next.add(execId);
      return next;
    });
  }

  function clearResults() {
    setResults(null);
    setExpanded(new Set());
  }

  async function submit(e) {
    e?.preventDefault();
    if (loading()) return;
    const pid = projectId();
    const q = query();
    if (pid === '' || !q.trim()) {
      toast.error('Please select a project and enter a search query');
      return;
    }
    const activeScopes = SCOPES.filter((s) => scopes()[s.key]).map((s) => s.key);
    setSubmitted({ query: q, regex: regex() });
    if (activeScopes.length === 0) {
      setExpanded(new Set());
      setResults({ total: 0, logs: [], files: [], hosts: [] });
      return;
    }
    setLoading(true);
    try {
      const data = await searchApi.search({
        project_id: Number(pid),
        q,
        scopes: activeScopes,
        regex: regex(),
        limit: LIMIT,
      });
      const logs = Array.isArray(data?.logs) ? data.logs : [];
      const files = Array.isArray(data?.files) ? data.files : [];
      const hosts = Array.isArray(data?.hosts) ? data.hosts : [];
      const total = typeof data?.total === 'number' ? data.total : logs.length + files.length + hosts.length;
      setExpanded(new Set());
      setResults({ total, logs, files, hosts });
    } catch (err) {
      toast.error(err.message || 'Search failed');
    } finally {
      setLoading(false);
    }
  }

  return (
    <div class="flex flex-col gap-3">
      <div>
        <h1 class="text-lg font-semibold leading-tight">Global Search</h1>
        <p class="text-sm" style={{ color: 'var(--text-muted)' }}>
          Search across all project data with regex support
        </p>
      </div>

      <form class="card p-3 flex flex-col gap-2.5" onSubmit={submit}>
        <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
          <div class="flex items-center gap-2">
            <label for="search-project" class="text-sm font-medium">
              Project
            </label>
            <select
              id="search-project"
              class="input w-60"
              value={projectId()}
              onChange={(e) => setProjectId(e.currentTarget.value)}
            >
              <option value="">Select a project</option>
              <For each={projects()}>
                {(p) => <option value={String(p.id)}>{p.name}</option>}
              </For>
            </select>
          </div>

          <div class="flex items-center gap-3">
            <span class="text-sm font-medium" style={{ color: 'var(--text-muted)' }}>
              Search in
            </span>
            <For each={SCOPES}>
              {(s) => (
                <label class="inline-flex items-center gap-1.5 text-sm cursor-pointer select-none">
                  <input
                    type="checkbox"
                    checked={scopes()[s.key]}
                    onChange={() => toggleScope(s.key)}
                    class="accent-[var(--accent)]"
                  />
                  <span>{s.label}</span>
                </label>
              )}
            </For>
          </div>
        </div>

        <div class="flex items-center gap-2">
          <input
            type="text"
            class="input flex-1 min-w-0 font-mono text-sm"
            placeholder={regex() ? 'Enter regex pattern...' : 'Enter search query...'}
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
          />
          <button
            type="button"
            class={regex() ? 'btn btn-primary' : 'btn'}
            aria-pressed={regex()}
            title="Toggle regex mode"
            onClick={() => setRegex((r) => !r)}
          >
            Regex
          </button>
          <button type="submit" class="btn btn-primary" disabled={loading()}>
            <SearchIcon size={14} />
            <span>{loading() ? 'Searching...' : 'Search'}</span>
          </button>
        </div>
      </form>

      <Show when={results()}>
        {(res) => (
          <div class="flex flex-col gap-3">
            <div class="flex items-center gap-3">
              <h2 class="text-base font-semibold tabular-nums">Results ({res().total})</h2>
              <button type="button" class="btn btn-sm" onClick={clearResults}>
                Clear
              </button>
            </div>

            <Show when={res().logs.length > 0}>
              <section class="card p-3 flex flex-col gap-2">
                <h3 class="text-sm font-semibold tabular-nums">
                  Execution Logs ({res().logs.length})
                </h3>
                <div class="flex flex-col gap-2">
                  <For each={res().logs}>
                    {(hit) => {
                      const matches = () => (Array.isArray(hit.matches) ? hit.matches : []);
                      const isExpanded = () => expanded().has(hit.execution_id);
                      const visibleMatches = createMemo(() => {
                        const list = matches();
                        if (isExpanded() || list.length <= SHOWN_MATCHES) return list;
                        return list.slice(0, SHOWN_MATCHES);
                      });
                      const hiddenCount = () => {
                        const diff = matches().length - SHOWN_MATCHES;
                        return !isExpanded() && diff > 0 ? diff : 0;
                      };

                      return (
                        <div
                          class="rounded border p-2.5 flex flex-col gap-1.5"
                          style={{ 'background-color': 'var(--surface-2)', 'border-color': 'var(--border)' }}
                        >
                          <div class="flex items-center justify-between gap-2 text-sm">
                            <button
                              type="button"
                              class="font-medium hover:underline cursor-pointer text-left"
                              style={{ color: 'var(--accent)' }}
                              onClick={() => navigate(`/execution/${hit.execution_id}`)}
                            >
                              Execution #{hit.execution_id}
                            </button>
                            <Show
                              when={hit.host_id != null}
                              fallback={
                                <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                                  No host
                                </span>
                              }
                            >
                              <button
                                type="button"
                                class="text-xs hover:underline cursor-pointer"
                                style={{ color: 'var(--accent)' }}
                                onClick={() => navigate(`/host/${hit.host_id}`)}
                              >
                                Host #{hit.host_id}
                              </button>
                            </Show>
                          </div>

                          <div
                            class="font-mono text-xs truncate"
                            style={{ color: 'var(--text-muted)' }}
                            title={hit.command}
                          >
                            {hit.command}
                          </div>

                          <div class="flex flex-col gap-1">
                            <For each={visibleMatches()}>
                              {(m) => (
                                <div
                                  class="rounded px-2 py-1 font-mono text-xs break-all whitespace-pre-wrap"
                                  style={{ 'background-color': 'var(--surface)' }}
                                >
                                  <span style={{ color: 'var(--text-muted)' }}>{m.field}: </span>
                                  <For each={splitSegments(m.text, highlighter())}>
                                    {(seg) => (
                                      <Show when={seg.hit} fallback={<span>{seg.text}</span>}>
                                        <span class="rounded-[2px] px-[1px] bg-yellow-400/25 text-yellow-700 dark:text-yellow-300">
                                          {seg.text}
                                        </span>
                                      </Show>
                                    )}
                                  </For>
                                </div>
                              )}
                            </For>
                          </div>

                          <Show when={hiddenCount() > 0}>
                            <div>
                              <button
                                type="button"
                                class="btn btn-sm"
                                onClick={() => toggleExpanded(hit.execution_id)}
                              >
                                +{hiddenCount()} more matches
                              </button>
                            </div>
                          </Show>
                          <Show when={isExpanded() && matches().length > SHOWN_MATCHES}>
                            <div>
                              <button
                                type="button"
                                class="btn btn-sm"
                                onClick={() => toggleExpanded(hit.execution_id)}
                              >
                                Show less
                              </button>
                            </div>
                          </Show>
                        </div>
                      );
                    }}
                  </For>
                </div>
              </section>
            </Show>

            <Show when={res().files.length > 0}>
              <section class="card p-3 flex flex-col gap-1.5">
                <h3 class="text-sm font-semibold tabular-nums">Files ({res().files.length})</h3>
                <div class="flex flex-col divide-y" style={{ 'border-color': 'var(--border)' }}>
                  <For each={res().files}>
                    {(f) => (
                      <div class="py-1.5 flex items-center justify-between gap-3 text-sm">
                        <div class="flex items-center gap-2 min-w-0">
                          <span class="truncate">{f.name}</span>
                          <span
                            class="font-mono text-xs truncate"
                            style={{ color: 'var(--text-muted)' }}
                            title={filePathLabel(f)}
                          >
                            {filePathLabel(f)}
                          </span>
                        </div>
                        <button
                          type="button"
                          class="text-xs hover:underline cursor-pointer shrink-0"
                          style={{ color: 'var(--accent)' }}
                          onClick={() => navigate(`/host/${f.host_id}`)}
                        >
                          Host #{f.host_id}
                        </button>
                      </div>
                    )}
                  </For>
                </div>
              </section>
            </Show>

            <Show when={res().hosts.length > 0}>
              <section class="card p-3 flex flex-col gap-1.5">
                <h3 class="text-sm font-semibold tabular-nums">Hosts ({res().hosts.length})</h3>
                <div class="flex flex-col divide-y" style={{ 'border-color': 'var(--border)' }}>
                  <For each={res().hosts}>
                    {(h) => (
                      <div class="py-1.5 flex items-center gap-2 text-sm">
                        <button
                          type="button"
                          class="font-medium hover:underline cursor-pointer"
                          style={{ color: 'var(--accent)' }}
                          onClick={() => navigate(`/host/${h.id}`)}
                        >
                          {hostLabel(h)}
                        </button>
                        <Show when={hostIpSuffix(h)}>
                          {(ip) => (
                            <span class="font-mono text-xs" style={{ color: 'var(--text-muted)' }}>
                              {ip()}
                            </span>
                          )}
                        </Show>
                      </div>
                    )}
                  </For>
                </div>
              </section>
            </Show>

            <Show when={res().total === 0}>
              <div class="card py-10 px-4 text-center">
                <div class="text-sm font-medium">No results found</div>
                <div class="text-xs mt-1" style={{ color: 'var(--text-muted)' }}>
                  Try a different search term or pattern
                </div>
              </div>
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}
