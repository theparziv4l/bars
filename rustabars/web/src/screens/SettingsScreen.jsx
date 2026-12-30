import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { ChevronDown, ChevronRight, Copy, RefreshCw } from 'lucide-solid';
import { settingsApi } from '../lib/api';
import { toast } from '../lib/toast';
import { copyText } from '../lib/clipboard.js';

function parsePositiveInt(text) {
  const trimmed = String(text ?? '').trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isSafeInteger(n) || n < 1) return null;
  return n;
}

function parsePort(text) {
  const n = parsePositiveInt(text);
  if (n === null || n > 65535) return null;
  return n;
}

async function handleCopy(value, successMsg) {
  try {
    await copyText(value);
    toast.info(successMsg);
  } catch {
    toast.error('Failed to copy to clipboard');
  }
}

export default function SettingsScreen() {
  const [data, setData] = createSignal(null);
  const [portText, setPortText] = createSignal('');
  const [loading, setLoading] = createSignal(true);
  const [saving, setSaving] = createSignal(false);
  const [toolsOpen, setToolsOpen] = createSignal(false);

  const [defaultTimeout, setDefaultTimeout] = createSignal(null);
  const [timeoutText, setTimeoutText] = createSignal('');
  const [savingApp, setSavingApp] = createSignal(false);

  const parsedTimeout = createMemo(() => parsePositiveInt(timeoutText()));
  const timeoutDiffers = createMemo(() => {
    const t = parsedTimeout();
    const cur = defaultTimeout();
    return t !== null && cur !== null && t !== cur;
  });

  const parsedPort = createMemo(() => parsePort(portText()));
  const currentPort = createMemo(() => data()?.config?.port ?? null);
  const portDiffers = createMemo(() => {
    const p = parsedPort();
    const cur = currentPort();
    return p !== null && cur !== null && p !== cur;
  });

  function applyResponse(res) {
    setData(res);
    if (res?.config?.port != null) {
      setPortText(String(res.config.port));
    }
  }

  async function load() {
    setLoading(true);
    try {
      const [appRes, mcpRes] = await Promise.all([settingsApi.get(), settingsApi.getMcp()]);
      if (appRes?.default_timeout != null) {
        setDefaultTimeout(appRes.default_timeout);
        setTimeoutText(String(appRes.default_timeout));
      }
      applyResponse(mcpRes);
    } catch (err) {
      toast.error(err.message || 'Failed to load settings');
    } finally {
      setLoading(false);
    }
  }

  onMount(load);

  async function saveTimeout() {
    if (!timeoutDiffers() || savingApp()) return;
    setSavingApp(true);
    try {
      const res = await settingsApi.update({ default_timeout: parsedTimeout() });
      setDefaultTimeout(res.default_timeout);
      setTimeoutText(String(res.default_timeout));
      toast.info(`Default timeout set to ${res.default_timeout}s`);
    } catch (err) {
      toast.error(err.message || 'Failed to save default timeout');
    } finally {
      setSavingApp(false);
    }
  }

  function onTimeoutKeyDown(e) {
    if (e.key === 'Enter' && timeoutDiffers()) {
      e.preventDefault();
      saveTimeout();
    }
  }

  async function update(patch, successMsg) {
    if (saving()) return;
    setSaving(true);
    try {
      const res = await settingsApi.updateMcp(patch);
      applyResponse(res);
      if (successMsg) toast.info(successMsg);
    } catch (err) {
      toast.error(err.message || 'Failed to save MCP settings');
    } finally {
      setSaving(false);
    }
  }

  function applyPort() {
    if (!portDiffers() || saving()) return;
    update({ port: parsedPort() });
  }

  function onPortKeyDown(e) {
    if (e.key === 'Enter' && portDiffers()) {
      e.preventDefault();
      applyPort();
    }
  }

  return (
    <div class="flex flex-col gap-5 max-w-4xl">
      <div class="flex flex-col gap-3">
        <div>
          <h1 class="text-lg font-semibold leading-tight">Execution</h1>
          <p class="text-sm mt-1" style={{ color: 'var(--text-muted)' }}>
            Default timeout applied to tasks without a custom timeout (and flow steps without a timeout override).
          </p>
        </div>

        <Show when={!loading() && defaultTimeout() !== null}>
          <div class="card p-4 flex flex-wrap items-center gap-3">
            <label for="default-timeout" class="text-sm font-medium">
              Default timeout (seconds)
            </label>
            <input
              id="default-timeout"
              type="text"
              inputmode="numeric"
              class="input w-28 font-mono tabular-nums"
              value={timeoutText()}
              disabled={savingApp()}
              onInput={(e) => setTimeoutText(e.currentTarget.value)}
              onKeyDown={onTimeoutKeyDown}
            />
            <button
              type="button"
              class="btn"
              disabled={!timeoutDiffers() || savingApp()}
              onClick={saveTimeout}
            >
              Save
            </button>
            <Show when={parsedTimeout() === null}>
              <span class="text-xs font-medium" style={{ color: 'var(--danger)' }}>
                Must be at least 1
              </span>
            </Show>
          </div>
        </Show>
      </div>

      <div class="flex flex-col gap-3">
      <div>
        <h2 class="text-lg font-semibold leading-tight">MCP server (reporting)</h2>
        <p class="text-sm mt-1" style={{ color: 'var(--text-muted)' }}>
          Lets an AI agent (Claude Code and other MCP clients) read this app's data to write
          reports: projects, scope and variables, hosts and services, run outputs with filtering,
          search, project files, and terminal screenshots saved as evidence. It cannot run commands
          and opens the database read-only. Every client needs the token below.
        </p>
      </div>

      <Show
        when={!loading() && data()}
        fallback={
          <Show
            when={loading()}
            fallback={
              <div class="card p-4 text-sm flex items-center gap-3">
                <span style={{ color: 'var(--danger)' }}>Could not load MCP settings.</span>
                <button type="button" class="btn btn-sm" onClick={load}>
                  Retry
                </button>
              </div>
            }
          >
            <div class="card p-4 text-sm" style={{ color: 'var(--text-muted)' }}>
              Loading settings...
            </div>
          </Show>
        }
      >
        {(info) => {
          const cfg = () => info().config || {};
          const tools = () => (Array.isArray(info().tools) ? info().tools : []);
          const displayUrl = () =>
            info().url || `http://${info().host || '127.0.0.1'}:${info().running_port ?? cfg().port}/mcp`;

          return (
            <div class="flex flex-col gap-3">
              <div class="card p-4 flex flex-col gap-3">
                <div class="flex flex-wrap items-center gap-x-5 gap-y-2">
                  <label class="inline-flex items-center gap-2 text-sm font-medium cursor-pointer select-none">
                    <input
                      type="checkbox"
                      checked={Boolean(cfg().enabled)}
                      disabled={saving()}
                      onChange={(e) => {
                        const next = e.currentTarget.checked;
                        e.currentTarget.checked = Boolean(cfg().enabled);
                        update({ enabled: next });
                      }}
                      class="accent-[var(--accent)]"
                    />
                    <span>Enable MCP server</span>
                  </label>

                  <div class="flex items-center gap-2">
                    <label for="mcp-port" class="text-sm font-medium">
                      Port
                    </label>
                    <input
                      id="mcp-port"
                      type="text"
                      inputmode="numeric"
                      class="input w-24 font-mono tabular-nums"
                      value={portText()}
                      disabled={saving()}
                      onInput={(e) => setPortText(e.currentTarget.value)}
                      onKeyDown={onPortKeyDown}
                    />
                    <button
                      type="button"
                      class="btn"
                      disabled={!portDiffers() || saving()}
                      onClick={applyPort}
                    >
                      Apply port
                    </button>
                    <Show when={parsedPort() === null}>
                      <span class="text-xs font-medium" style={{ color: 'var(--danger)' }}>
                        1-65535
                      </span>
                    </Show>
                  </div>
                </div>

                <label
                  class="inline-flex items-center gap-2 text-sm cursor-pointer select-none w-fit"
                  title="Listen on every interface instead of 127.0.0.1 only"
                >
                  <input
                    type="checkbox"
                    checked={Boolean(cfg().lan)}
                    disabled={saving()}
                    onChange={(e) => {
                      const next = e.currentTarget.checked;
                      e.currentTarget.checked = Boolean(cfg().lan);
                      update({ lan: next });
                    }}
                    class="accent-[var(--accent)]"
                  />
                  <span>Allow connections from other machines (LAN)</span>
                </label>

                <Show when={cfg().lan}>
                  <div
                    class="rounded border px-3 py-2 text-xs leading-relaxed"
                    style={{
                      'border-color': 'var(--warning)',
                      'background-color': 'rgba(245, 158, 11, 0.1)',
                      color: 'var(--text)',
                    }}
                  >
                    Plain HTTP: the token and the data (credentials included) cross the network
                    unencrypted. Use it on a trusted network only, and allow the port in the
                    firewall if one is on.
                  </div>
                  <Show when={info().host === '127.0.0.1'}>
                    <div class="text-xs font-medium" style={{ color: 'var(--danger)' }}>
                      No LAN address found; the command below uses 127.0.0.1.
                    </div>
                  </Show>
                </Show>

                <div class="flex flex-wrap items-center gap-2 text-sm pt-1 border-t" style={{ 'border-color': 'var(--border)' }}>
                  <span style={{ color: 'var(--text-muted)' }}>Status:</span>
                  <Show
                    when={info().running}
                    fallback={
                      <Show
                        when={info().error}
                        fallback={
                          <span style={{ color: 'var(--text-muted)' }}>stopped</span>
                        }
                      >
                        {(err) => (
                          <span class="font-medium break-all" style={{ color: 'var(--danger)' }}>
                            failed to start: {err()}
                          </span>
                        )}
                      </Show>
                    }
                  >
                    <span class="font-medium font-mono text-xs text-emerald-700 dark:text-emerald-400">
                      running at {displayUrl()}
                    </span>
                  </Show>
                </div>
              </div>

              <div class="card p-4 flex flex-col gap-2.5">
                <div>
                  <h2 class="text-sm font-semibold">Add to Claude Code</h2>
                  <p class="text-xs mt-0.5" style={{ color: 'var(--text-muted)' }}>
                    {cfg().lan
                      ? 'Paste this in a terminal on the machine where the agent runs (add -s user to keep it for every project):'
                      : 'Paste this in a terminal on this machine (add -s user to keep it for every project):'}
                  </p>
                </div>

                <div class="flex items-start gap-2">
                  <textarea
                    readonly
                    rows={2}
                    class="input flex-1 font-mono text-xs resize-y"
                    style={{ 'background-color': 'var(--surface-2)' }}
                    value={info().claude_command || ''}
                    onClick={(e) => e.currentTarget.select()}
                  />
                  <button
                    type="button"
                    class="btn shrink-0"
                    onClick={() => handleCopy(info().claude_command || '', 'Command copied')}
                  >
                    <Copy size={14} />
                    <span>Copy</span>
                  </button>
                </div>

                <div class="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    class="btn btn-sm"
                    disabled={saving()}
                    title="Clients using the old token stop working"
                    onClick={() => update({ regenerate_token: true }, 'New token generated')}
                  >
                    <RefreshCw size={13} />
                    <span>New token</span>
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm"
                    onClick={() => handleCopy(displayUrl(), 'URL copied')}
                  >
                    <Copy size={13} />
                    <span>Copy URL</span>
                  </button>
                </div>
              </div>

              <div class="card">
                <button
                  type="button"
                  class="w-full px-4 py-2.5 flex items-center justify-between text-sm font-semibold cursor-pointer hover:bg-[var(--surface-2)]"
                  aria-expanded={toolsOpen()}
                  onClick={() => setToolsOpen((o) => !o)}
                >
                  <span class="flex items-center gap-1.5">
                    <Show when={toolsOpen()} fallback={<ChevronRight size={15} />}>
                      <ChevronDown size={15} />
                    </Show>
                    <span>Tools</span>
                  </span>
                  <span class="text-xs font-normal tabular-nums" style={{ color: 'var(--text-muted)' }}>
                    {tools().length}
                  </span>
                </button>

                <Show when={toolsOpen()}>
                  <div class="border-t px-4 py-2 flex flex-col divide-y" style={{ 'border-color': 'var(--border)' }}>
                    <For each={tools()}>
                      {(t) => (
                        <div class="py-2 flex flex-wrap items-baseline gap-x-2.5 gap-y-0.5 text-sm">
                          <code class="font-mono text-xs font-medium">{t?.name || ''}</code>
                          <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                            {t?.description || ''}
                          </span>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </div>
            </div>
          );
        }}
      </Show>
      </div>
    </div>
  );
}
