import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import {
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  Download,
  Maximize2,
  Minimize2,
  Search,
  Square,
  Trash2,
  X,
  ArrowDownToLine,
} from 'lucide-solid';
import { executionsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { toast } from '../lib/toast.js';
import { copyText } from '../lib/clipboard.js';
import StatusBadge from './StatusBadge.jsx';
import VirtualList from './VirtualList.jsx';
import Confirm from './Confirm.jsx';

const LIVE_CAP_BYTES = 2 * 1024 * 1024;
const LIVE_SLACK_BYTES = 256 * 1024;
const TRUNC_MARKER = '\u2026 output truncated, full output after completion';
const MAX_LINE_CHARS = 20_000;
const ROW_HEIGHT = 20;
const TERMINAL = new Set(['completed', 'failed', 'timeout', 'cancelled']);

function isTerminalStatus(status) {
  return TERMINAL.has(String(status || '').toLowerCase());
}

function splitLines(text) {
  if (!text) return [];
  const normalized = text.indexOf('\r') === -1 ? text : text.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');
  if (lines.length > 0 && lines[lines.length - 1] === '') {
    lines.pop();
  }
  return lines;
}

function parseUtcMs(ts) {
  if (!ts) return NaN;
  let s = String(ts).trim();
  if (!s) return NaN;
  if (/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}/.test(s)) {
    s = s.replace(' ', 'T');
  }
  if (!/[zZ]|[+-]\d{2}:?\d{2}$/.test(s)) {
    s += 'Z';
  }
  return Date.parse(s);
}

function formatUtc(ts) {
  const ms = parseUtcMs(ts);
  if (!Number.isFinite(ms)) return ts ? String(ts) : 'Pending';
  const d = new Date(ms);
  const pad = (n) => String(n).padStart(2, '0');
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())} UTC`;
}

function formatShortUtc(ts) {
  const ms = parseUtcMs(ts);
  if (!Number.isFinite(ms)) return ts ? String(ts) : 'Pending';
  const d = new Date(ms);
  const pad = (n) => String(n).padStart(2, '0');
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
}

function formatDuration(startedAt, completedAt, nowMs) {
  const start = parseUtcMs(startedAt);
  if (!Number.isFinite(start)) return '';
  const end = completedAt ? parseUtcMs(completedAt) : nowMs;
  if (!Number.isFinite(end) || end < start) return '';
  const sec = (end - start) / 1000;
  if (sec < 10) return `${sec.toFixed(1)}s`;
  const total = Math.floor(sec);
  if (total < 60) return `${total}s`;
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, '0')}m ${String(s).padStart(2, '0')}s`;
  return `${m}m ${String(s).padStart(2, '0')}s`;
}

function hasParsedOutput(val) {
  if (val === null || val === undefined) return false;
  if (typeof val === 'string') return val.trim().length > 0;
  if (Array.isArray(val)) return val.length > 0;
  if (typeof val === 'object') return Object.keys(val).length > 0;
  return true;
}

function formatParsedOutput(val) {
  if (!hasParsedOutput(val)) return '';
  if (typeof val === 'string') return val;
  try {
    return JSON.stringify(val, null, 2);
  } catch {
    return String(val);
  }
}

function lowerBoundMatchLine(matches, lineIndex) {
  let lo = 0;
  let hi = matches.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (matches[mid].line < lineIndex) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

function sliceDisplayLine(raw) {
  if (raw.length <= MAX_LINE_CHARS) return { shown: raw, cut: 0 };
  return { shown: raw.slice(0, MAX_LINE_CHARS), cut: raw.length - MAX_LINE_CHARS };
}

function buildHighlightedNodes(lineText, matches, lineIndex, currentMatchIdx) {
  const { shown, cut } = sliceDisplayLine(lineText);
  if (!matches || matches.length === 0) {
    if (cut === 0) return shown;
    return (
      <>
        {shown}
        <span class="opacity-55">{` \u2026 [${cut} more chars not shown; Copy has everything]`}</span>
      </>
    );
  }

  let i = lowerBoundMatchLine(matches, lineIndex);
  if (i >= matches.length || matches[i].line !== lineIndex) {
    if (cut === 0) return shown;
    return (
      <>
        {shown}
        <span class="opacity-55">{` \u2026 [${cut} more chars not shown; Copy has everything]`}</span>
      </>
    );
  }

  const parts = [];
  let pos = 0;
  while (i < matches.length && matches[i].line === lineIndex) {
    const m = matches[i];
    if (m.start >= pos && m.start < shown.length) {
      if (m.start > pos) {
        parts.push(shown.slice(pos, m.start));
      }
      const end = Math.min(m.end, shown.length);
      const isCurrent = i === currentMatchIdx;
      parts.push(
        <mark
          class={
            isCurrent
              ? 'rounded-[2px] bg-amber-400 text-black'
              : 'rounded-[2px] bg-yellow-300/60 text-inherit dark:bg-yellow-500/35'
          }
        >
          {shown.slice(m.start, end)}
        </mark>
      );
      pos = end;
    }
    i++;
  }
  if (pos < shown.length) {
    parts.push(shown.slice(pos));
  }
  if (cut > 0) {
    parts.push(
      <span class="opacity-55">{` \u2026 [${cut} more chars not shown; Copy has everything]`}</span>
    );
  }
  return parts;
}

function downloadTextFile(filename, text) {
  const blob = new Blob([text], { type: 'text/plain;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function OutputViewer(props) {
  const live = useLive();

  const [internalId, setInternalId] = createSignal(props.executionId ?? null);
  const [execution, setExecution] = createSignal(null);
  const [itemName, setItemName] = createSignal('');
  const [history, setHistory] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal('');
  const [activeTab, setActiveTab] = createSignal('combined');
  const [followTail, setFollowTail] = createSignal(true);
  const [fullscreen, setFullscreen] = createSignal(false);
  const [confirmDelete, setConfirmDelete] = createSignal(false);
  const [busyAction, setBusyAction] = createSignal(false);
  const [copiedCmd, setCopiedCmd] = createSignal(false);
  const [copiedOut, setCopiedOut] = createSignal(false);
  const [nowMs, setNowMs] = createSignal(Date.now());

  const [searchQuery, setSearchQuery] = createSignal('');
  const [matchCursor, setMatchCursor] = createSignal(0);

  // Live output buffer: flat line array capped at 2 MiB tail.
  let liveBuf = [];
  let liveBytes = 0;
  let liveExecId = null;
  let unsubLive = null;
  let loadSeq = 0;
  let listApi = null;
  let searchInputEl = null;

  const [liveTick, setLiveTick] = createSignal(0);

  const selectedId = createMemo(() => {
    const val = internalId();
    return val === null || val === undefined || Number.isNaN(Number(val)) ? null : Number(val);
  });

  // Sync when parent changes executionId prop.
  createEffect(() => {
    const extId = props.executionId;
    if (extId !== undefined && extId !== null && !Number.isNaN(Number(extId))) {
      setInternalId(Number(extId));
    }
  });

  function clearLiveSub() {
    if (unsubLive) {
      unsubLive();
      unsubLive = null;
    }
    liveExecId = null;
  }

  function trimLiveTail() {
    if (liveBytes <= LIVE_CAP_BYTES + LIVE_SLACK_BYTES) return;
    let startIdx = 0;
    if (liveBuf.length > 0 && liveBuf[0] === TRUNC_MARKER) {
      liveBytes -= liveBuf[0].length + 1;
      startIdx = 1;
    }
    while (startIdx < liveBuf.length && liveBytes > LIVE_CAP_BYTES) {
      liveBytes -= liveBuf[startIdx].length + 1;
      startIdx++;
    }
    liveBuf = [TRUNC_MARKER, ...liveBuf.slice(startIdx)];
    liveBytes += TRUNC_MARKER.length + 1;
  }

  function seedLiveBuffer(id, text) {
    liveBuf = splitLines(text || '');
    liveBytes = 0;
    for (let i = 0; i < liveBuf.length; i++) {
      liveBytes += liveBuf[i].length + 1;
    }
    trimLiveTail();
    liveExecId = id;
    setLiveTick((t) => t + 1);
  }

  function appendLiveChunk(chunk) {
    let appended = false;
    const list = Array.isArray(chunk) ? chunk : [chunk];
    for (const item of list) {
      if (item === null || item === undefined) continue;
      const raw = typeof item === 'string' ? item : item.text ?? item.line;
      if (raw === null || raw === undefined) continue;
      const text = String(raw);
      if (text === '') {
        liveBuf.push('');
        liveBytes += 1;
        appended = true;
        continue;
      }
      const lines = splitLines(text);
      if (lines.length === 0) continue;
      for (let i = 0; i < lines.length; i++) {
        liveBuf.push(lines[i]);
        liveBytes += lines[i].length + 1;
      }
      appended = true;
    }
    if (!appended) return;
    trimLiveTail();
    setLiveTick((t) => t + 1);
  }

  function ensureLiveSub(id, seedText) {
    if (liveExecId !== id) {
      seedLiveBuffer(id, seedText);
    } else if (liveBuf.length === 0 && seedText) {
      seedLiveBuffer(id, seedText);
    }
    if (liveExecId === id && !unsubLive) {
      unsubLive = live.subscribeOutput(id, appendLiveChunk);
    }
  }

  async function loadHistory(itemId) {
    if (!itemId) {
      setHistory([]);
      return;
    }
    try {
      const rows = await executionsApi.history(itemId);
      setHistory(Array.isArray(rows) ? rows : []);
    } catch {
      // Non-fatal; keep existing history
    }
  }

  async function loadExecution(id, opts = {}) {
    if (id === null) {
      clearLiveSub();
      setExecution(null);
      setItemName('');
      setHistory([]);
      setError('');
      return;
    }
    const seq = ++loadSeq;
    if (!opts.silent) {
      setLoading(true);
      setError('');
    }
    try {
      const res = await executionsApi.get(id);
      if (seq !== loadSeq) return;
      const exec = res && res.execution ? res.execution : res;
      if (!exec || !exec.id) {
        setExecution(null);
        setError('Execution not found.');
        clearLiveSub();
        return;
      }
      setExecution(exec);
      setItemName(res && res.item_name ? res.item_name : '');
      setError('');

      const running = !isTerminalStatus(exec.status);
      if (running) {
        const seed =
          res && typeof res.live_output === 'string' && res.live_output.length > 0
            ? res.live_output
            : live.getLiveOutput(id);
        ensureLiveSub(id, seed);
      } else {
        clearLiveSub();
      }

      if (!opts.skipHistory) {
        loadHistory(exec.item_id);
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      setError(err.message || 'Failed to load execution');
      if (!opts.silent) {
        setExecution(null);
        clearLiveSub();
      }
    } finally {
      if (seq === loadSeq && !opts.silent) {
        setLoading(false);
      }
    }
  }

  // Initial load & reload when selectedId changes.
  createEffect(() => {
    const id = selectedId();
    clearLiveSub();
    liveBuf = [];
    liveBytes = 0;
    setMatchCursor(0);
    setFollowTail(true);
    setActiveTab('combined');
    if (id !== null) {
      loadExecution(id);
    } else {
      setExecution(null);
      setHistory([]);
      setItemName('');
      setError('');
    }
  });

  // Reload from DB when generation bumps and this execution flipped out of running (or isn't loaded yet).
  let lastGen = live.generation();
  let lastReloadGen = -1;
  createEffect(() => {
    const gen = live.generation();
    if (gen === lastGen) return;
    lastGen = gen;
    const id = selectedId();
    if (id === null) return;
    const exec = execution();
    if (!exec) {
      lastReloadGen = gen;
      loadExecution(id, { silent: true });
      return;
    }
    const wasRunning = !isTerminalStatus(exec.status);
    if (wasRunning && !live.runningIds().has(id)) {
      lastReloadGen = gen;
      loadExecution(id, { silent: true });
    }
  });

  // React to resync, status transitions (e.g. pending -> running), and item history updates.
  const unsubEvents = live.subscribeEvents((ev) => {
    const id = selectedId();
    if (id === null || !ev) return;
    if (ev.type === 'resync') {
      loadExecution(id, { silent: true });
      return;
    }
    if (ev.type === 'execution_status' && Number(ev.execution_id) === id) {
      if (lastReloadGen !== live.generation()) {
        lastReloadGen = live.generation();
        loadExecution(id, { silent: true });
      }
      return;
    }
    const exec = execution();
    if (exec && ev.type === 'item_updated' && Number(ev.item_id) === Number(exec.item_id)) {
      loadHistory(exec.item_id);
    }
  });

  // Elapsed timer while running.
  createEffect(() => {
    const exec = execution();
    if (!exec || isTerminalStatus(exec.status)) return;
    setNowMs(Date.now());
    const timer = setInterval(() => setNowMs(Date.now()), 1000);
    onCleanup(() => clearInterval(timer));
  });

  // Escape exits fullscreen (bubble phase so Modal/Confirm capture handler takes priority).
  createEffect(() => {
    if (!fullscreen()) return;
    const onKeyDown = (e) => {
      if (e.key === 'Escape' && !confirmDelete()) {
        e.preventDefault();
        setFullscreen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown, false);
    onCleanup(() => window.removeEventListener('keydown', onKeyDown, false));
  });

  onCleanup(() => {
    clearLiveSub();
    unsubEvents();
  });

  const isRunning = createMemo(() => {
    const exec = execution();
    return Boolean(exec && !isTerminalStatus(exec.status));
  });

  const hasStderr = createMemo(() => {
    const exec = execution();
    return Boolean(exec && typeof exec.stderr === 'string' && exec.stderr.length > 0);
  });

  const parsedText = createMemo(() => {
    const exec = execution();
    return exec ? formatParsedOutput(exec.parsed_output) : '';
  });

  const hasParsed = createMemo(() => parsedText().length > 0);

  const showTabs = createMemo(() => !isRunning() && (hasStderr() || hasParsed()));

  // Keep active tab valid when switching executions or finishing.
  createEffect(() => {
    if (!showTabs()) return;
    const tab = activeTab();
    if (tab === 'stderr' && !hasStderr()) setActiveTab('combined');
    if (tab === 'parsed' && !hasParsed()) setActiveTab('combined');
  });

  const stdoutLines = createMemo(() => {
    const exec = execution();
    if (!exec || isRunning()) return [];
    return splitLines(exec.stdout || '');
  });

  const stderrLines = createMemo(() => {
    const exec = execution();
    if (!exec || isRunning()) return [];
    return splitLines(exec.stderr || '');
  });

  const parsedLines = createMemo(() => {
    if (isRunning()) return [];
    return splitLines(parsedText());
  });

  const displayLines = createMemo(() => {
    if (isRunning()) {
      liveTick();
      return liveBuf.slice();
    }
    const tab = showTabs() ? activeTab() : 'stdout';
    if (tab === 'stderr') return stderrLines();
    if (tab === 'parsed') return parsedLines();
    if (tab === 'combined') {
      const out = stdoutLines();
      const err = stderrLines();
      if (err.length === 0) return out;
      if (out.length === 0) return err;
      return [...out, '--- stderr ---', ...err];
    }
    return stdoutLines();
  });

  const fullTabText = createMemo(() => {
    if (isRunning()) {
      liveTick();
      return liveBuf.join('\n');
    }
    const exec = execution();
    if (!exec) return '';
    const tab = showTabs() ? activeTab() : 'stdout';
    if (tab === 'stderr') return exec.stderr || '';
    if (tab === 'parsed') return parsedText();
    if (tab === 'combined') {
      const out = exec.stdout || '';
      const err = exec.stderr || '';
      if (!err) return out;
      if (!out) return err;
      return `${out}${out.endsWith('\n') ? '' : '\n'}--- stderr ---\n${err}`;
    }
    return exec.stdout || '';
  });

  const gutterDigits = createMemo(() => Math.max(2, String(displayLines().length).length));

  // Search matches across flat line array (case-insensitive substring).
  const matches = createMemo(() => {
    const raw = searchQuery();
    if (!raw) return [];
    const needle = raw.toLowerCase();
    const lines = displayLines();
    const found = [];
    for (let i = 0; i < lines.length; i++) {
      const lc = lines[i].toLowerCase();
      let from = 0;
      while (from <= lc.length - needle.length) {
        const idx = lc.indexOf(needle, from);
        if (idx === -1) break;
        found.push({ line: i, start: idx, end: idx + needle.length });
        from = idx + needle.length;
      }
    }
    return found;
  });

  const clampedCursor = createMemo(() => {
    const len = matches().length;
    if (len === 0) return 0;
    const c = matchCursor();
    return c >= len ? len - 1 : c < 0 ? 0 : c;
  });

  const activeMatchIdx = createMemo(() => (matches().length > 0 ? clampedCursor() : -1));

  // Jump to first match when search query changes.
  let prevQuery = '';
  createEffect(() => {
    const q = searchQuery();
    const list = matches();
    if (q !== prevQuery) {
      prevQuery = q;
      setMatchCursor(0);
      if (q && list.length > 0) {
        setFollowTail(false);
        jumpToLine(list[0].line);
      }
    }
  });

  // Auto-scroll to bottom while running and followTail is enabled.
  createEffect(() => {
    const len = displayLines().length;
    if (isRunning() && followTail() && len > 0 && listApi) {
      queueMicrotask(() => {
        if (followTail() && listApi) listApi.scrollToBottom();
      });
    }
  });

  function jumpToLine(lineIndex) {
    if (!listApi) return;
    const el = listApi.getEl();
    if (!el) {
      listApi.scrollToIndex(lineIndex);
      return;
    }
    const targetTop = lineIndex * ROW_HEIGHT - Math.max(0, (el.clientHeight - ROW_HEIGHT) / 2);
    el.scrollTop = Math.max(0, targetTop);
  }

  function stepMatch(forward) {
    const total = matches().length;
    if (total === 0) return;
    const cur = clampedCursor();
    const next = forward ? (cur + 1) % total : (cur + total - 1) % total;
    setMatchCursor(next);
    setFollowTail(false);
    jumpToLine(matches()[next].line);
  }

  function handleListScroll(e) {
    if (!isRunning()) return;
    const el = e.currentTarget;
    const distFromBottom = el.scrollHeight - el.clientHeight - el.scrollTop;
    if (distFromBottom > ROW_HEIGHT * 2) {
      if (followTail()) setFollowTail(false);
    } else if (!followTail()) {
      setFollowTail(true);
    }
  }

  function handleHistoryChange(e) {
    const nextId = Number(e.currentTarget.value);
    if (!Number.isFinite(nextId) || nextId === selectedId()) return;
    if (typeof props.onSelectExecution === 'function') {
      props.onSelectExecution(nextId);
    } else {
      setInternalId(nextId);
    }
  }

  async function handleCopyCommand() {
    const cmd = execution()?.command;
    if (!cmd) return;
    try {
      await copyText(cmd);
      setCopiedCmd(true);
      toast.info('Command copied');
      setTimeout(() => setCopiedCmd(false), 1500);
    } catch {
      toast.error('Failed to copy command');
    }
  }

  async function handleCopyOutput() {
    const text = fullTabText();
    if (!text) return;
    try {
      await copyText(text);
      setCopiedOut(true);
      toast.info('Output copied');
      setTimeout(() => setCopiedOut(false), 1500);
    } catch {
      toast.error('Failed to copy output');
    }
  }

  function handleDownload() {
    const id = selectedId();
    const text = fullTabText();
    if (id === null || !text) return;
    const tab = isRunning() ? 'live' : showTabs() ? activeTab() : 'stdout';
    downloadTextFile(`execution-${id}-${tab}.txt`, text);
  }

  async function handleCancel() {
    const id = selectedId();
    if (id === null || busyAction()) return;
    setBusyAction(true);
    try {
      await executionsApi.cancel(id);
      toast.info('Cancellation requested');
    } catch (err) {
      toast.error(err.message || 'Failed to stop execution');
    } finally {
      setBusyAction(false);
    }
  }

  async function handleDeleteConfirmed() {
    const id = selectedId();
    setConfirmDelete(false);
    if (id === null || busyAction()) return;
    setBusyAction(true);
    try {
      await executionsApi.delete(id);
      toast.info('Execution deleted');
      if (typeof props.onDeleted === 'function') {
        props.onDeleted();
        return;
      }
      const next = history().find((h) => h.id !== id);
      setHistory((prev) => prev.filter((h) => h.id !== id));
      if (next) {
        if (typeof props.onSelectExecution === 'function') {
          props.onSelectExecution(next.id);
        } else {
          setInternalId(next.id);
        }
      } else {
        setInternalId(null);
      }
    } catch (err) {
      toast.error(err.message || 'Failed to delete execution');
    } finally {
      setBusyAction(false);
    }
  }

  function toggleFollowTail() {
    const next = !followTail();
    setFollowTail(next);
    if (next && listApi) {
      listApi.scrollToBottom();
    }
  }

  const rootClass = () =>
    fullscreen()
      ? 'fixed inset-0 z-50 flex flex-col p-3 gap-2'
      : `flex h-full min-h-0 flex-col ${props.compact ? 'gap-1.5' : 'gap-2'}`;

  const durationText = createMemo(() => {
    const exec = execution();
    if (!exec) return '';
    return formatDuration(exec.started_at, exec.completed_at, nowMs());
  });

  const emptyMessage = createMemo(() => {
    if (isRunning()) return 'Waiting for output\u2026';
    const tab = showTabs() ? activeTab() : 'stdout';
    if (tab === 'stderr') return 'No stderr output';
    if (tab === 'parsed') return 'No parsed output';
    return 'No output';
  });

  return (
    <div
      class={rootClass()}
      style={{
        'background-color': fullscreen() ? 'var(--bg)' : 'transparent',
      }}
    >
      <Show
        when={selectedId() !== null}
        fallback={
          <div
            class="card flex flex-1 items-center justify-center p-6 text-sm italic"
            style={{ color: 'var(--text-muted)' }}
          >
            No executions remaining
          </div>
        }
      >
        <Show
          when={!loading() || execution()}
          fallback={
            <div
              class="card flex flex-1 items-center justify-center p-6 text-sm"
              style={{ color: 'var(--text-muted)' }}
            >
              Loading execution…
            </div>
          }
        >
          <Show
            when={execution()}
            fallback={
              <div
                class="card flex flex-1 items-center justify-center p-6 text-sm"
                style={{ color: 'var(--danger)' }}
              >
                {error() || 'Execution not found.'}
              </div>
            }
          >
            {(exec) => (
              <>
                {/* Top metadata & action toolbar */}
                <div
                  class={`card flex shrink-0 flex-wrap items-center justify-between gap-2 ${
                    props.compact ? 'px-2.5 py-1.5' : 'px-3 py-2'
                  }`}
                >
                  <div class="flex flex-wrap items-center gap-2 min-w-0">
                    <Show when={itemName()}>
                      <span
                        class="text-xs font-semibold truncate max-w-[220px]"
                        style={{ color: 'var(--text)' }}
                        title={itemName()}
                      >
                        {itemName()}
                      </span>
                    </Show>

                    <StatusBadge status={exec().status} />

                    <Show when={exec().exit_code !== null && exec().exit_code !== undefined}>
                      <span
                        class="font-mono text-xs tabular-nums"
                        style={{
                          color: exec().exit_code === 0 ? 'var(--success)' : 'var(--danger)',
                        }}
                      >
                        exit {exec().exit_code}
                      </span>
                    </Show>

                    <Show when={exec().started_at || exec().created_at}>
                      <span
                        class="font-mono text-[11px] tabular-nums"
                        style={{ color: 'var(--text-muted)' }}
                        title={formatUtc(exec().started_at || exec().created_at)}
                      >
                        {formatUtc(exec().started_at || exec().created_at)}
                      </span>
                    </Show>

                    <Show when={durationText()}>
                      <span
                        class="font-mono text-[11px] tabular-nums"
                        style={{ color: 'var(--text-muted)' }}
                      >
                        ({durationText()})
                      </span>
                    </Show>

                    <Show when={isRunning()}>
                      <span class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                        live: stdout + stderr
                      </span>
                    </Show>
                  </div>

                  <div class="flex flex-wrap items-center gap-1.5">
                    <Show when={history().length > 0}>
                      <select
                        class="input !w-auto !py-1 !text-xs font-mono"
                        aria-label="Execution history"
                        value={String(selectedId())}
                        onChange={handleHistoryChange}
                      >
                        <For each={history()}>
                          {(h) => (
                            <option value={String(h.id)}>
                              {`v${h.version} \u2014 ${h.status} \u2014 ${formatShortUtc(h.started_at)} UTC`}
                            </option>
                          )}
                        </For>
                      </select>
                    </Show>

                    <button
                      type="button"
                      class={followTail() ? 'btn btn-sm !border-[var(--accent)] !text-[var(--accent)]' : 'btn btn-sm'}
                      title={followTail() ? 'Following tail (click to pause)' : 'Follow tail'}
                      onClick={toggleFollowTail}
                    >
                      <ArrowDownToLine class="h-3.5 w-3.5" />
                      <span class="hidden sm:inline">Follow</span>
                    </button>

                    <button
                      type="button"
                      class="btn btn-sm"
                      title="Copy output"
                      disabled={displayLines().length === 0}
                      onClick={handleCopyOutput}
                    >
                      <Show when={copiedOut()} fallback={<Copy class="h-3.5 w-3.5" />}>
                        <Check class="h-3.5 w-3.5" style={{ color: 'var(--success)' }} />
                      </Show>
                      <span class="hidden sm:inline">Copy</span>
                    </button>

                    <button
                      type="button"
                      class="btn btn-sm"
                      title="Download .txt"
                      disabled={displayLines().length === 0}
                      onClick={handleDownload}
                    >
                      <Download class="h-3.5 w-3.5" />
                      <span class="hidden sm:inline">.txt</span>
                    </button>

                    <Show when={isRunning()}>
                      <button
                        type="button"
                        class="btn btn-danger btn-sm"
                        disabled={busyAction()}
                        onClick={handleCancel}
                        title="Stop execution"
                      >
                        <Square class="h-3.5 w-3.5" />
                        <span>Stop</span>
                      </button>
                    </Show>

                    <button
                      type="button"
                      class="btn btn-sm"
                      disabled={isRunning() || busyAction()}
                      onClick={() => setConfirmDelete(true)}
                      title={isRunning() ? 'Cannot delete while running' : 'Delete execution'}
                      aria-label="Delete execution"
                    >
                      <Trash2 class="h-3.5 w-3.5" />
                    </button>

                    <button
                      type="button"
                      class="btn btn-sm"
                      onClick={() => setFullscreen((v) => !v)}
                      title={fullscreen() ? 'Exit fullscreen (Esc)' : 'Fullscreen'}
                      aria-label={fullscreen() ? 'Exit fullscreen' : 'Fullscreen'}
                    >
                      <Show when={fullscreen()} fallback={<Maximize2 class="h-3.5 w-3.5" />}>
                        <Minimize2 class="h-3.5 w-3.5" />
                      </Show>
                    </button>
                  </div>
                </div>

                {/* Command bar (click to copy) */}
                <button
                  type="button"
                  class="card flex shrink-0 items-start gap-2 px-3 py-1.5 text-left font-mono text-xs cursor-pointer hover:opacity-90"
                  title="Click to copy command"
                  onClick={handleCopyCommand}
                >
                  <span class="shrink-0 font-semibold" style={{ color: 'var(--success)' }}>
                    $
                  </span>
                  <span class="min-w-0 flex-1 break-all" style={{ color: 'var(--accent)' }}>
                    {exec().command}
                  </span>
                  <Show when={copiedCmd()} fallback={<Copy class="h-3.5 w-3.5 shrink-0 mt-0.5 opacity-60" />}>
                    <Check class="h-3.5 w-3.5 shrink-0 mt-0.5" style={{ color: 'var(--success)' }} />
                  </Show>
                </button>

                {/* Tabs (completed runs with stderr or parsed_output) & search bar */}
                <div class="card flex shrink-0 flex-wrap items-center justify-between gap-2 px-2.5 py-1.5">
                  <div class="flex items-center gap-1">
                    <Show
                      when={showTabs()}
                      fallback={
                        <span class="px-1.5 text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                          {isRunning() ? 'Live Output' : 'Output'}
                        </span>
                      }
                    >
                      <For
                        each={[
                          { id: 'combined', label: 'Combined', show: true },
                          { id: 'stdout', label: 'Stdout', show: true },
                          { id: 'stderr', label: 'Stderr', show: hasStderr() },
                          { id: 'parsed', label: 'Parsed', show: hasParsed() },
                        ].filter((t) => t.show)}
                      >
                        {(tab) => (
                          <button
                            type="button"
                            class={
                              activeTab() === tab.id
                                ? 'btn btn-primary btn-sm'
                                : 'btn btn-ghost btn-sm'
                            }
                            onClick={() => {
                              setActiveTab(tab.id);
                              setMatchCursor(0);
                            }}
                          >
                            {tab.label}
                          </button>
                        )}
                      </For>
                    </Show>

                    <span
                      class="ml-2 font-mono text-[11px] tabular-nums"
                      style={{ color: 'var(--text-muted)' }}
                    >
                      {displayLines().length} lines
                    </span>
                  </div>

                  {/* In-output search */}
                  <div class="flex items-center gap-1.5">
                    <div class="relative flex items-center">
                      <Search
                        class="pointer-events-none absolute left-2 h-3.5 w-3.5"
                        style={{ color: 'var(--text-muted)' }}
                      />
                      <input
                        ref={(el) => {
                          searchInputEl = el;
                        }}
                        type="text"
                        class="input !py-1 !pl-7 !pr-6 !text-xs w-44 sm:w-56"
                        placeholder="Search output…"
                        value={searchQuery()}
                        onInput={(e) => setSearchQuery(e.currentTarget.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') {
                            e.preventDefault();
                            stepMatch(!e.shiftKey);
                          } else if (e.key === 'Escape' && searchQuery()) {
                            e.stopPropagation();
                            setSearchQuery('');
                          }
                        }}
                      />
                      <Show when={searchQuery()}>
                        <button
                          type="button"
                          class="absolute right-1.5 p-0.5 rounded hover:opacity-80"
                          style={{ color: 'var(--text-muted)' }}
                          aria-label="Clear search"
                          onClick={() => {
                            setSearchQuery('');
                            if (searchInputEl) searchInputEl.focus();
                          }}
                        >
                          <X class="h-3 w-3" />
                        </button>
                      </Show>
                    </div>

                    <Show when={searchQuery()}>
                      <span
                        class="font-mono text-xs tabular-nums min-w-[3.5rem] text-center"
                        style={{ color: matches().length > 0 ? 'var(--text)' : 'var(--text-muted)' }}
                      >
                        {matches().length > 0
                          ? `${clampedCursor() + 1} / ${matches().length}`
                          : '0 / 0'}
                      </span>
                      <button
                        type="button"
                        class="btn btn-sm !px-1.5"
                        title="Previous match (Shift+Enter)"
                        disabled={matches().length === 0}
                        onClick={() => stepMatch(false)}
                      >
                        <ChevronUp class="h-3.5 w-3.5" />
                      </button>
                      <button
                        type="button"
                        class="btn btn-sm !px-1.5"
                        title="Next match (Enter)"
                        disabled={matches().length === 0}
                        onClick={() => stepMatch(true)}
                      >
                        <ChevronDown class="h-3.5 w-3.5" />
                      </button>
                    </Show>
                  </div>
                </div>

                {/* Virtualized terminal output */}
                <div
                  class={`flex-1 min-h-0 flex flex-col rounded border bg-white text-zinc-900 dark:bg-[#141418] dark:text-zinc-100 ${
                    props.compact ? 'min-h-[220px]' : 'min-h-[300px]'
                  }`}
                  style={{ 'border-color': 'var(--border)' }}
                >
                  <Show
                    when={displayLines().length > 0}
                    fallback={
                      <div class="flex flex-1 items-center justify-center p-6 font-mono text-xs italic opacity-60">
                        {emptyMessage()}
                      </div>
                    }
                  >
                    <VirtualList
                      items={displayLines()}
                      rowHeight={ROW_HEIGHT}
                      overscan={12}
                      class="flex-1 min-h-0 font-mono text-[12px]"
                      onScroll={handleListScroll}
                      apiRef={(api) => {
                        listApi = api;
                      }}
                    >
                      {(line, index) => {
                        const isMarker =
                          line === TRUNC_MARKER || (line === '--- stderr ---' && showTabs() && activeTab() === 'combined');
                        return (
                          <div
                            class="flex items-center whitespace-pre leading-[20px] min-w-full w-max hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
                            style={{ height: `${ROW_HEIGHT}px` }}
                          >
                            <span
                              class="shrink-0 select-none text-right tabular-nums px-2 border-r bg-zinc-50 text-zinc-400 dark:bg-[#1a1a20] dark:text-zinc-500"
                              style={{
                                width: `${gutterDigits() + 2.5}ch`,
                                'border-color': 'var(--border)',
                              }}
                            >
                              {index + 1}
                            </span>
                            <span
                              class={`px-2.5 whitespace-pre ${
                                isMarker ? 'italic text-amber-600 dark:text-amber-400' : ''
                              }`}
                            >
                              {buildHighlightedNodes(line, matches(), index, activeMatchIdx())}
                            </span>
                          </div>
                        );
                      }}
                    </VirtualList>
                  </Show>
                </div>
              </>
            )}
          </Show>
        </Show>
      </Show>

      <Confirm
        open={confirmDelete()}
        title="Delete execution"
        message={`Delete execution #${selectedId()}? This removes its output and discovered files permanently.`}
        confirmLabel="Delete"
        danger
        onConfirm={handleDeleteConfirmed}
        onCancel={() => setConfirmDelete(false)}
      />
    </div>
  );
}

export default OutputViewer;
