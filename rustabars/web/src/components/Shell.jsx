import { createSignal, For, Show } from 'solid-js';
import {
  Check,
  FolderKanban,
  Library,
  Menu,
  Monitor,
  Moon,
  Search,
  Settings,
  Sun,
  X,
} from 'lucide-solid';
import { nav, navigate, sectionOf, titleOf } from '../lib/router.js';
import { resetZoom, setTheme, theme, zoom, zoomIn, zoomOut } from '../lib/theme.js';
import { toast, toasts } from '../lib/toast.js';
import { useLive } from '../lib/ws.js';

const SOURCE_URL = 'https://github.com/saidtunc/bars';

const NAV_ITEMS = [
  { name: 'dashboard', label: 'Dashboard', path: '/', icon: FolderKanban },
  { name: 'library', label: 'Library', path: '/library', icon: Library },
  { name: 'search', label: 'Search', path: '/search', icon: Search },
  { name: 'settings', label: 'Settings', path: '/settings', icon: Settings },
];

const THEME_OPTIONS = [
  { id: 'light', label: 'Light', icon: Sun },
  { id: 'dark', label: 'Dark', icon: Moon },
  { id: 'system', label: 'System', icon: Monitor },
];

export function Shell(props) {
  const live = useLive();
  const [sidebarOpen, setSidebarOpen] = createSignal(false);

  const activeSection = () => sectionOf(nav().name);
  const pageTitle = () => titleOf(nav().name);
  const runningCount = () => live.runningIds().size;
  const zoomPct = () => `${Math.round(zoom() * 100)}%`;

  function handleNav(path) {
    navigate(path);
    setSidebarOpen(false);
  }

  function SidebarContent() {
    return (
      <div class="flex h-full flex-col">
        <div
          class="flex h-11 shrink-0 items-center justify-between border-b px-3"
          style={{ 'border-color': 'var(--border)' }}
        >
          <span class="text-sm font-semibold tracking-tight">Rustabars</span>
          <button
            type="button"
            class="btn btn-ghost btn-sm p-1 lg:hidden"
            aria-label="Close sidebar"
            onClick={() => setSidebarOpen(false)}
          >
            <X class="h-4 w-4" />
          </button>
        </div>

        <nav class="flex flex-1 flex-col gap-0.5 overflow-y-auto p-2">
          <For each={NAV_ITEMS}>
            {(item) => {
              const Icon = item.icon;
              const isActive = () => activeSection() === item.name;
              return (
                <button
                  type="button"
                  class={`flex w-full cursor-pointer items-center gap-2 rounded border px-2.5 py-1.5 text-left text-sm ${
                    isActive() ? 'font-medium' : 'border-transparent hover:bg-[var(--surface-2)]'
                  }`}
                  style={
                    isActive()
                      ? {
                          'background-color': 'var(--surface-2)',
                          'border-color': 'var(--border)',
                          color: 'var(--text)',
                        }
                      : { color: 'var(--text-muted)' }
                  }
                  onClick={() => handleNav(item.path)}
                >
                  <Icon class="h-4 w-4 shrink-0" />
                  <span>{item.label}</span>
                </button>
              );
            }}
          </For>
        </nav>

        <div
          class="flex shrink-0 flex-col gap-2 border-t p-2.5 text-xs"
          style={{ 'border-color': 'var(--border)' }}
        >
          <div>
            <div class="mb-1 text-[11px]" style={{ color: 'var(--text-muted)' }}>
              Appearance
            </div>
            <div class="grid grid-cols-3 gap-1">
              <For each={THEME_OPTIONS}>
                {(opt) => {
                  const Icon = opt.icon;
                  const active = () => theme() === opt.id;
                  return (
                    <button
                      type="button"
                      class={`btn btn-sm gap-1 px-1 ${active() ? 'btn-primary' : ''}`}
                      title={opt.label}
                      onClick={() => setTheme(opt.id)}
                    >
                      <Icon class="h-3 w-3 shrink-0" />
                      <span>{opt.label}</span>
                    </button>
                  );
                }}
              </For>
            </div>
          </div>

          <div class="flex items-center gap-1">
            <button
              type="button"
              class="btn btn-sm flex-1"
              title="Smaller text (Ctrl -)"
              onClick={zoomOut}
            >
              A-
            </button>
            <button
              type="button"
              class="btn btn-sm flex-1 tabular-nums"
              title="Reset text size (Ctrl 0)"
              onClick={resetZoom}
            >
              {zoomPct()}
            </button>
            <button
              type="button"
              class="btn btn-sm flex-1"
              title="Larger text (Ctrl +)"
              onClick={zoomIn}
            >
              A+
            </button>
          </div>

          <div class="border-t pt-2" style={{ 'border-color': 'var(--border)' }}>
            <a
              href={SOURCE_URL}
              target="_blank"
              rel="noreferrer"
              class="text-[11px] hover:underline"
              style={{ color: 'var(--accent)' }}
            >
              Rustabars — AGPL-3.0 · Source
            </a>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div
      class="flex h-screen w-screen overflow-hidden"
      style={{ 'background-color': 'var(--bg)', color: 'var(--text)' }}
    >
      {/* Desktop sidebar */}
      <aside
        class="hidden w-52 shrink-0 border-r lg:block"
        style={{ 'background-color': 'var(--surface)', 'border-color': 'var(--border)' }}
      >
        <SidebarContent />
      </aside>

      {/* Mobile sidebar drawer */}
      <Show when={sidebarOpen()}>
        <div class="fixed inset-0 z-40 flex lg:hidden">
          <div class="fixed inset-0 bg-black/50" onClick={() => setSidebarOpen(false)} />
          <aside
            class="relative z-10 w-56 border-r"
            style={{ 'background-color': 'var(--surface)', 'border-color': 'var(--border)' }}
          >
            <SidebarContent />
          </aside>
        </div>
      </Show>

      {/* Right column: header + main + toast bar */}
      <div class="flex min-w-0 flex-1 flex-col">
        <header
          class="flex h-11 shrink-0 items-center justify-between border-b px-3"
          style={{ 'background-color': 'var(--surface)', 'border-color': 'var(--border)' }}
        >
          <div class="flex min-w-0 items-center gap-2">
            <button
              type="button"
              class="btn btn-ghost btn-sm p-1 lg:hidden"
              aria-label="Open menu"
              onClick={() => setSidebarOpen(true)}
            >
              <Menu class="h-4 w-4" />
            </button>
            <h1 class="truncate text-sm font-semibold">{pageTitle()}</h1>
          </div>

          <div class="flex items-center gap-3 text-xs">
            <Show when={runningCount() > 0}>
              <span
                class="rounded border px-2 py-0.5 tabular-nums"
                style={{
                  'border-color': 'var(--accent)',
                  color: 'var(--accent)',
                  'background-color': 'color-mix(in srgb, var(--accent) 12%, transparent)',
                }}
              >
                {runningCount()} running
              </span>
            </Show>
            <span
              class="inline-flex items-center gap-1.5"
              title={live.connected() ? 'Live updates connected' : 'Live updates disconnected'}
              style={{ color: 'var(--text-muted)' }}
            >
              <span
                class="h-2 w-2 rounded-full"
                style={{ 'background-color': live.connected() ? 'var(--success)' : 'var(--danger)' }}
              />
              <span class="hidden sm:inline">{live.connected() ? 'Live' : 'Offline'}</span>
            </span>
          </div>
        </header>

        <main class="min-h-0 flex-1 overflow-auto p-3">{props.children}</main>

        {/* Bottom toast bar matching ui/shell.rs */}
        <Show when={toasts().length > 0}>
          <div
            class="flex shrink-0 flex-col gap-1 border-t px-3 py-2 text-xs"
            style={{ 'background-color': 'var(--surface)', 'border-color': 'var(--border)' }}
          >
            <div class="flex flex-col gap-1">
              <For each={toasts()}>
                {(t) => (
                  <div
                    class="flex items-center gap-1.5"
                    style={{
                      color: t.kind === 'info' ? 'var(--success)' : 'var(--danger)',
                    }}
                  >
                    <Show when={t.kind === 'info'}>
                      <Check class="h-3.5 w-3.5 shrink-0" />
                    </Show>
                    <span class="min-w-0 flex-1 break-words">{t.message}</span>
                  </div>
                )}
              </For>
            </div>
            <div>
              <button type="button" class="btn btn-sm" onClick={() => toast.dismissAll()}>
                Dismiss
              </button>
            </div>
          </div>
        </Show>
      </div>
    </div>
  );
}

export default Shell;
