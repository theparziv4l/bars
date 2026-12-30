import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import {
  ArrowLeft,
  ChevronDown,
  ChevronUp,
  ExternalLink,
  Pause,
  Play,
  RefreshCw,
  Square,
  X,
} from 'lucide-solid';
import { flowsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { nav, navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import StatusBadge from '../components/StatusBadge.jsx';
import FlowCanvas from '../components/FlowCanvas.jsx';
import OutputViewer from '../components/OutputViewer.jsx';
import FlowRunModal from '../components/FlowRunModal.jsx';

const AUTO_X = 200;
const AUTO_Y = 50;
const AUTO_STEP_Y = 140;
const PREVIEW_CHARS = 40;
const NODE_WIDTH = 280;
const DEFAULT_PANEL_HEIGHT = 300;
const MIN_PANEL_HEIGHT = 160;
const EDGE_REF = /\{(\d+)\.(\w+)\}/;
const TERMINAL_FLOW = new Set(['completed', 'failed', 'cancelled']);

function isTerminalFlow(status) {
  return TERMINAL_FLOW.has(String(status || '').toLowerCase());
}

function shortRunId(id) {
  if (!id) return '';
  return `${String(id).slice(0, 8)}...`;
}

function previewCommand(cmd) {
  const s = String(cmd || '');
  if (s.length > PREVIEW_CHARS) {
    return `${s.slice(0, PREVIEW_CHARS)}...`;
  }
  return s;
}

function shortUtcTime(ts) {
  if (!ts) return '';
  let s = String(ts).trim();
  if (/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}/.test(s)) s = s.replace(' ', 'T');
  if (!/[zZ]|[+-]\d{2}:?\d{2}$/.test(s)) s += 'Z';
  const ms = Date.parse(s);
  if (!Number.isFinite(ms)) return String(ts).slice(0, 16);
  const d = new Date(ms);
  const pad = (n) => String(n).padStart(2, '0');
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
}

function targetsSummary(targets) {
  if (!Array.isArray(targets) || targets.length === 0) return '';
  const head = targets.slice(0, 3).filter((t) => typeof t === 'string').join(', ');
  if (targets.length > 3) return `${head} +${targets.length - 3}`;
  return head;
}

function nodeStateFor(stepStatus, allStatuses, runStatus) {
  if (stepStatus && stepStatus.status) {
    return String(stepStatus.status).toLowerCase();
  }
  const rs = String(runStatus || '').toLowerCase();
  const order = stepStatus ? stepStatus.order_index : Infinity;
  if (rs === 'completed' || allStatuses.some((o) => o.order_index > order && o.status != null)) {
    return 'skipped';
  }
  return 'pending';
}

const NODE_COLORS = {
  completed: {
    border: '#10b981',
    bg: 'color-mix(in srgb, var(--surface) 88%, #10b981 12%)',
    dot: '#10b981',
  },
  running: {
    border: '#3b82f6',
    bg: 'color-mix(in srgb, var(--surface) 88%, #3b82f6 12%)',
    dot: '#3b82f6',
  },
  failed: {
    border: '#ef4444',
    bg: 'color-mix(in srgb, var(--surface) 88%, #ef4444 12%)',
    dot: '#ef4444',
  },
  timeout: {
    border: '#f59e0b',
    bg: 'color-mix(in srgb, var(--surface) 88%, #f59e0b 12%)',
    dot: '#f59e0b',
  },
  cancelled: {
    border: '#6b7280',
    bg: 'var(--surface-2)',
    dot: '#6b7280',
  },
  skipped: {
    border: 'var(--border)',
    bg: 'var(--surface-2)',
    dot: '#6b7280',
  },
  pending: {
    border: 'var(--border)',
    bg: 'var(--surface)',
    dot: '#9ca3af',
  },
};

function stepSignature(flowId, entries) {
  return `${flowId}|${entries.map((e) => `${e.step.id}:${e.step.order_index}:${e.item.id}`).join(',')}`;
}

function parseSavedPos(pos) {
  if (!pos || typeof pos !== 'object') return null;
  const x = typeof pos.x === 'number' ? pos.x : NaN;
  const y = typeof pos.y === 'number' ? pos.y : NaN;
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return { x, y };
}

function stageOf(val) {
  if (typeof val === 'number' && Number.isFinite(val)) return val;
  if (typeof val === 'string' && /^-?\d+$/.test(val.trim())) return Number(val.trim());
  return null;
}

function buildLayout(flow, entries) {
  let autoY = AUTO_Y;
  const positions = new Map();
  for (const entry of entries) {
    const saved = parseSavedPos(entry.step.ui_position);
    if (saved) {
      positions.set(entry.step.id, saved);
    } else {
      positions.set(entry.step.id, { x: AUTO_X, y: autoY });
      autoY += AUTO_STEP_Y;
    }
  }

  const edgeSet = new Set();
  const edgeList = [];
  const addEdge = (fromStage, toPred) => {
    for (let s = 0; s < entries.length; s++) {
      if (entries[s].step.order_index !== fromStage) continue;
      for (let t = 0; t < entries.length; t++) {
        if (t === s || !toPred(t)) continue;
        const fromId = entries[s].step.id;
        const toId = entries[t].step.id;
        const key = `${fromId}->${toId}`;
        if (!edgeSet.has(key)) {
          edgeSet.add(key);
          edgeList.push({ id: key, from: fromId, to: toId });
        }
      }
    }
  };

  // Mapping edges: first {stage.var} match in each mapping entry feeds this step.
  for (let t = 0; t < entries.length; t++) {
    const mapping = entries[t].step.input_mapping;
    if (!mapping || typeof mapping !== 'object') continue;
    for (const val of Object.values(mapping)) {
      const expr =
        typeof val === 'string'
          ? val
          : val && typeof val === 'object' && typeof val.source === 'string'
            ? val.source
            : '';
      const m = expr.match(EDGE_REF);
      if (m) {
        addEdge(Number(m[1]), (idx) => idx === t);
      }
    }
  }

  // Saved edges from flow_definition.edges
  const savedEdges = flow?.flow_definition?.edges;
  if (Array.isArray(savedEdges)) {
    for (const e of savedEdges) {
      const src = stageOf(e?.source);
      const dst = stageOf(e?.target);
      if (src !== null && dst !== null) {
        addEdge(src, (idx) => entries[idx].step.order_index === dst);
      }
    }
  }

  return { positions, edgeList };
}

export function FlowViewerScreen() {
  const live = useLive();
  const runId = createMemo(() => String(nav().params.id || ''));

  const [run, setRun] = createSignal(null);
  const [flow, setFlow] = createSignal(null);
  const [stepEntries, setStepEntries] = createSignal([]);
  const [runs, setRuns] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [execModalOpen, setExecModalOpen] = createSignal(false);

  // Cached layout (only rebuilt when step set or flow changes, never on status updates)
  const [layoutSig, setLayoutSig] = createSignal('');
  const [layout, setLayout] = createSignal({ positions: new Map(), edgeList: [] });

  // Live per-step status map (updated on every generation bump)
  const [stepStateMap, setStepStateMap] = createSignal({});

  // Selected step & bottom split panel
  const [selectedStepId, setSelectedStepId] = createSignal(null);
  const [panelCollapsed, setPanelCollapsed] = createSignal(false);
  const [panelHeight, setPanelHeight] = createSignal(DEFAULT_PANEL_HEIGHT);

  let canvasApi = null;
  let needsFit = false;
  let lastRunId = '';
  let lastFlowStatus = null;
  let lastFlowId = null;
  let loadSeq = 0;

  async function loadRuns(flowId) {
    if (!flowId) return;
    try {
      const list = await flowsApi.runs(flowId);
      setRuns(Array.isArray(list) ? list : []);
    } catch {
      // Keep existing run list on transient failure
    }
  }

  async function loadRun(id, opts = {}) {
    if (!id) return;
    const seq = ++loadSeq;
    if (!opts.silent) setLoading(true);
    try {
      const data = await flowsApi.getRun(id);
      if (seq !== loadSeq) return;
      const nextRun = data.run;
      const nextFlow = data.flow;
      const nextSteps = Array.isArray(data.steps) ? data.steps : [];

      // Finish toast on transition from non-terminal to terminal
      if (lastRunId === id && lastFlowStatus && !isTerminalFlow(lastFlowStatus) && isTerminalFlow(nextRun.status)) {
        if (nextRun.status === 'completed') {
          toast.info('Flow completed');
        } else if (nextRun.status === 'failed') {
          toast.error(`Flow failed: ${nextRun.error || 'unknown error'}`);
        }
      }

      const prevStatus = lastRunId === id ? lastFlowStatus : null;
      const prevFlowId = lastRunId === id ? lastFlowId : null;
      lastFlowStatus = nextRun.status;
      lastFlowId = nextRun.flow_id;
      setError('');
      setRun(nextRun);
      setFlow(nextFlow);

      // Rebuild layout ONLY when step signature changes or forced
      const sig = stepSignature(nextFlow.id, nextSteps);
      if (opts.force || sig !== layoutSig()) {
        setLayoutSig(sig);
        setLayout(buildLayout(nextFlow, nextSteps));
        setStepEntries(nextSteps);
        if (needsFit) {
          needsFit = false;
          requestAnimationFrame(() => canvasApi?.fitView());
        }
      }

      // Always update per-step status map without rebuilding layout
      const allStatuses = nextSteps.map((s) => s.status);
      const nextStateMap = {};
      for (const entry of nextSteps) {
        const sid = entry.step.id;
        nextStateMap[sid] = {
          state: nodeStateFor(entry.status, allStatuses, nextRun.status),
          status: entry.status,
          fallback_execution_id: entry.fallback_execution_id ?? null,
        };
      }
      setStepStateMap(nextStateMap);

      if (opts.force || runs().length === 0 || prevStatus !== nextRun.status || prevFlowId !== nextRun.flow_id) {
        loadRuns(nextRun.flow_id);
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      setError(err.message || 'Failed to load flow run');
    } finally {
      if (seq === loadSeq && !opts.silent) {
        setLoading(false);
      }
    }
  }

  // Initial load & reset when route runId changes
  createEffect(() => {
    const id = runId();
    if (!id || id === lastRunId) return;
    lastRunId = id;
    lastFlowStatus = null;
    lastFlowId = null;
    needsFit = true;
    setLayoutSig('');
    setRun(null);
    setFlow(null);
    setStepEntries([]);
    setStepStateMap({});
    setRuns([]);
    setSelectedStepId(null);
    setPanelCollapsed(false);
    setError('');
    loadRun(id, { force: true });
  });

  // Refresh reactively whenever live generation() ticks (no polling)
  let lastGen = live.generation();
  createEffect(() => {
    const gen = live.generation();
    if (gen === lastGen) return;
    lastGen = gen;
    const id = runId();
    if (id) loadRun(id, { silent: true });
  });

  // Derived nodes for FlowCanvas (positions come from cached layout so nodes stay put on status updates)
  const canvasNodes = createMemo(() => {
    const posMap = layout().positions;
    return stepEntries().map((entry) => {
      const p = posMap.get(entry.step.id) || { x: AUTO_X, y: AUTO_Y };
      return {
        id: entry.step.id,
        x: p.x,
        y: p.y,
        width: NODE_WIDTH,
        data: entry,
      };
    });
  });

  // Derived edges colored blue when target step is running
  const canvasEdges = createMemo(() => {
    const sm = stepStateMap();
    return layout().edgeList.map((e) => ({
      ...e,
      active: sm[e.to]?.state === 'running',
    }));
  });

  const selectedEntry = createMemo(() => {
    const sid = selectedStepId();
    if (sid === null) return null;
    return stepEntries().find((e) => e.step.id === sid) || null;
  });

  const selectedExecInfo = createMemo(() => {
    const entry = selectedEntry();
    if (!entry) return { execId: null, isFallback: false, state: 'pending' };
    const info = stepStateMap()[entry.step.id];
    const own = info?.status?.execution_id ?? null;
    const fallback = info?.fallback_execution_id ?? null;
    return {
      execId: own ?? fallback ?? null,
      isFallback: own === null && fallback !== null,
      state: info?.state || 'pending',
    };
  });

  function handleBack() {
    const pid = flow()?.project_id;
    if (pid != null) {
      navigate(`/project/${pid}`, { openTab: 'flows' });
    } else {
      navigate('/library');
    }
  }

  function handleRefresh() {
    const id = runId();
    if (id) loadRun(id, { force: true });
  }

  async function runAction(fn, okMsg) {
    const id = runId();
    if (!id || busy()) return;
    setBusy(true);
    try {
      await fn(id);
      toast.info(okMsg);
      loadRun(id, { silent: true, force: true });
    } catch (err) {
      toast.error(err.message || 'Action failed');
    } finally {
      setBusy(false);
    }
  }

  function handleSelectNode(id) {
    if (id === null) return;
    setSelectedStepId(id);
    setPanelCollapsed(false);
  }

  function handleRunSelect(e) {
    const nextId = e.currentTarget.value;
    if (nextId && nextId !== runId()) {
      navigate(`/flow-run/${nextId}`);
    }
  }

  // Bottom split panel resize handle
  let resizeState = null;
  function handleResizeStart(e) {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture?.(e.pointerId);
    resizeState = {
      pointerId: e.pointerId,
      startY: e.clientY,
      startHeight: panelHeight(),
    };
  }
  function handleResizeMove(e) {
    if (!resizeState || e.pointerId !== resizeState.pointerId) return;
    const maxH = Math.max(MIN_PANEL_HEIGHT, Math.floor(window.innerHeight * 0.72));
    const next = resizeState.startHeight + (resizeState.startY - e.clientY);
    setPanelHeight(Math.max(MIN_PANEL_HEIGHT, Math.min(maxH, next)));
  }
  function handleResizeEnd(e) {
    if (!resizeState || e.pointerId !== resizeState.pointerId) return;
    e.currentTarget.releasePointerCapture?.(e.pointerId);
    resizeState = null;
  }

  onCleanup(() => {
    resizeState = null;
  });

  const runStatus = createMemo(() => String(run()?.status || '').toLowerCase());
  const targetCount = createMemo(() => {
    const t = run()?.targets;
    return Array.isArray(t) ? t.length : 0;
  });

  function renderStepNode(node) {
    const entry = node.data;
    const step = entry.step;
    const item = entry.item;
    const info = createMemo(() => stepStateMap()[step.id] || { state: 'pending', status: null });
    const palette = createMemo(() => NODE_COLORS[info().state] || NODE_COLORS.pending);
    const isSelected = createMemo(() => selectedStepId() === step.id);
    const modeLabel = () => {
      const m = step.target_mode;
      return m && m !== 'inherit' ? String(m) : '';
    };
    const startedTime = () => shortUtcTime(info().status?.started_at);
    const batch = () => info().status?.batch || null;

    return (
      <div
        class="rounded-md px-3 py-2.5 text-left"
        style={{
          'background-color': palette().bg,
          border: `${isSelected() ? 2.5 : 1.5}px solid ${isSelected() ? 'var(--accent)' : palette().border}`,
          'min-height': '92px',
          opacity: info().state === 'skipped' ? 0.72 : 1,
        }}
      >
        {/* Top row: status dot, stage, name, status label */}
        <div class="flex items-start justify-between gap-2">
          <div class="flex min-w-0 items-center gap-1.5">
            <span
              class="inline-block h-2 w-2 shrink-0 rounded-full"
              style={{ 'background-color': palette().dot }}
            />
            <span
              class="shrink-0 rounded px-1 py-0 font-mono text-[10px] font-medium"
              style={{
                'background-color': 'var(--surface-2)',
                color: 'var(--text-muted)',
              }}
            >
              {`S${step.order_index}`}
            </span>
            <span
              class="truncate text-xs font-semibold"
              style={{ color: 'var(--text)' }}
              title={item.name || 'Unknown'}
            >
              {item.name || 'Unknown'}
            </span>
          </div>
          <span
            class="shrink-0 text-[10px] font-medium uppercase tracking-wide"
            style={{ color: palette().dot }}
          >
            {info().state}
          </span>
        </div>

        {/* Command preview */}
        <div
          class="mt-1.5 truncate font-mono text-[10px]"
          style={{ color: 'var(--text-muted)' }}
          title={item.command_template || ''}
        >
          {previewCommand(item.command_template)}
        </div>

        {/* Badges row */}
        <div class="mt-2 flex flex-wrap items-center gap-1.5">
          <Show when={modeLabel()}>
            <span
              class="rounded px-1.5 py-0 text-[10px] font-medium"
              style={{
                'background-color': 'rgba(168, 85, 247, 0.16)',
                color: 'var(--purple)',
              }}
            >
              {modeLabel()}
            </span>
          </Show>
          <Show when={startedTime()}>
            <span
              class="font-mono text-[10px] tabular-nums"
              style={{ color: 'var(--text-muted)' }}
            >
              {startedTime()}
            </span>
          </Show>
          <Show when={batch()}>
            {(b) => (
              <span
                class="rounded px-1.5 py-0 text-[10px] font-medium tabular-nums"
                style={{
                  'background-color': 'rgba(59, 130, 246, 0.16)',
                  color: 'var(--accent)',
                }}
              >
                {`${b().successful}/${b().total} targets`}
              </span>
            )}
          </Show>
        </div>
      </div>
    );
  }

  return (
    <div class="flex h-full min-h-0 flex-col">
      {/* Header */}
      <div
        class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2"
        style={{ 'background-color': 'var(--surface)' }}
      >
        <div class="flex min-w-0 items-center gap-3">
          <button type="button" class="btn btn-sm" onClick={handleBack}>
            <ArrowLeft class="h-3.5 w-3.5" />
            <span>Back</span>
          </button>

          <div class="min-w-0">
            <div class="flex items-center gap-2">
              <h1 class="truncate text-sm font-semibold">
                {flow()?.name || (loading() ? 'Loading...' : 'Flow Run')}
              </h1>
              <Show when={run()}>
                <StatusBadge status={run().status} size="xs" />
              </Show>
            </div>
            <Show when={run()}>
              <div class="flex items-center gap-2 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                <Show when={targetCount() > 0}>
                  <span class="tabular-nums">{`${targetCount()} target${targetCount() === 1 ? '' : 's'}`}</span>
                </Show>
                <span class="font-mono">{shortRunId(run().id)}</span>
                <Show when={targetsSummary(run().targets)}>
                  <span class="truncate max-w-[240px]" title={String(run().targets.join(', '))}>
                    {targetsSummary(run().targets)}
                  </span>
                </Show>
              </div>
            </Show>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          {/* Run selector dropdown */}
          <Show when={runs().length > 0}>
            <select
              class="input w-auto max-w-[280px] text-xs font-mono"
              value={runId()}
              onChange={handleRunSelect}
              aria-label="Select flow run"
            >
              <For each={runs()}>
                {(r) => (
                  <option value={r.id}>
                    {`${shortUtcTime(r.created_at) || r.created_at} · ${r.status} · ${shortRunId(r.id)}`}
                  </option>
                )}
              </For>
            </select>
          </Show>

          <button type="button" class="btn btn-sm" onClick={handleRefresh} title="Refresh run">
            <RefreshCw class="h-3.5 w-3.5" />
            <span>Refresh</span>
          </button>

          <Show when={run()}>
            <Show when={runStatus() === 'running'}>
              <button
                type="button"
                class="btn btn-sm"
                style={{
                  'background-color': 'var(--purple)',
                  'border-color': 'var(--purple)',
                  color: '#ffffff',
                }}
                disabled={busy()}
                onClick={() => runAction((id) => flowsApi.pauseRun(id), 'Execution paused')}
              >
                <Pause class="h-3.5 w-3.5" />
                <span>Pause</span>
              </button>
              <button
                type="button"
                class="btn btn-danger btn-sm"
                disabled={busy()}
                onClick={() => runAction((id) => flowsApi.cancelRun(id), 'Execution stopped')}
              >
                <Square class="h-3.5 w-3.5" />
                <span>Stop</span>
              </button>
            </Show>

            <Show when={runStatus() === 'paused'}>
              <button
                type="button"
                class="btn btn-sm"
                style={{
                  'background-color': 'var(--success)',
                  'border-color': 'var(--success)',
                  color: '#ffffff',
                }}
                disabled={busy()}
                onClick={() => runAction((id) => flowsApi.resumeRun(id), 'Execution resumed')}
              >
                <Play class="h-3.5 w-3.5" />
                <span>Resume</span>
              </button>
              <button
                type="button"
                class="btn btn-danger btn-sm"
                disabled={busy()}
                onClick={() => runAction((id) => flowsApi.cancelRun(id), 'Execution stopped')}
              >
                <Square class="h-3.5 w-3.5" />
                <span>Stop</span>
              </button>
            </Show>

            <Show when={runStatus() !== 'running' && runStatus() !== 'paused'}>
              <button
                type="button"
                class="btn btn-sm"
                style={{
                  'background-color': 'var(--success)',
                  'border-color': 'var(--success)',
                  color: '#ffffff',
                }}
                disabled={busy() || !flow()}
                onClick={() => setExecModalOpen(true)}
              >
                <Play class="h-3.5 w-3.5" />
                <span>Execute</span>
              </button>
            </Show>
          </Show>
        </div>
      </div>

      {/* Refresh / load error banner */}
      <Show when={error()}>
        <div
          class="shrink-0 border-b px-3 py-1.5 text-xs"
          style={{
            'background-color': 'color-mix(in srgb, var(--surface) 88%, var(--danger) 12%)',
            color: 'var(--danger)',
          }}
        >
          {run() ? `Could not refresh (showing last data): ${error()}` : error()}
        </div>
      </Show>

      {/* Main content area: canvas + collapsible bottom split panel */}
      <div class="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        <Show
          when={run() || loading()}
          fallback={
            <div class="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-sm" style={{ color: 'var(--text-muted)' }}>
              <span>{error() || 'Flow run not found.'}</span>
              <button type="button" class="btn btn-sm" onClick={handleRefresh}>
                Retry
              </button>
            </div>
          }
        >
          <Show
            when={stepEntries().length > 0}
            fallback={
              <div class="flex flex-1 items-center justify-center p-6 text-sm italic" style={{ color: 'var(--text-muted)' }}>
                {loading() ? 'Loading flow graph...' : 'This flow has no steps.'}
              </div>
            }
          >
            <div class="min-h-0 flex-1">
              <FlowCanvas
                nodes={canvasNodes()}
                edges={canvasEdges()}
                interactive={false}
                selectedNodeId={selectedStepId()}
                onSelectNode={handleSelectNode}
                renderNode={renderStepNode}
                apiRef={(api) => { canvasApi = api; }}
              />
            </div>
          </Show>
        </Show>

        {/* Collapsible & resizable bottom output panel */}
        <Show when={selectedEntry()}>
          {(entry) => (
            <div
              class="flex shrink-0 flex-col border-t"
              style={{
                'background-color': 'var(--surface)',
                height: panelCollapsed() ? 'auto' : `${panelHeight()}px`,
              }}
            >
              {/* Resize handle */}
              <Show when={!panelCollapsed()}>
                <div
                  class="h-1.5 w-full shrink-0 cursor-row-resize hover:bg-[var(--accent)]/40"
                  title="Drag to resize output panel"
                  onPointerDown={handleResizeStart}
                  onPointerMove={handleResizeMove}
                  onPointerUp={handleResizeEnd}
                  onPointerCancel={handleResizeEnd}
                />
              </Show>

              {/* Panel header */}
              <div
                class="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5"
                style={{ 'background-color': 'var(--surface-2)' }}
              >
                <div class="flex min-w-0 items-center gap-2">
                  <span class="rounded px-1.5 py-0 font-mono text-[10px] font-medium card">
                    {`S${entry().step.order_index}`}
                  </span>
                  <span class="truncate text-xs font-semibold">{entry().item.name || 'Step Output'}</span>
                  <StatusBadge status={selectedExecInfo().state} size="xs" />
                  <Show when={selectedExecInfo().execId !== null}>
                    <span class="font-mono text-[11px]" style={{ color: 'var(--text-muted)' }}>
                      {`#${selectedExecInfo().execId}${selectedExecInfo().isFallback ? ' (latest)' : ''}`}
                    </span>
                  </Show>
                </div>

                <div class="flex items-center gap-1">
                  <Show when={selectedExecInfo().execId !== null}>
                    <button
                      type="button"
                      class="btn btn-ghost btn-sm"
                      title="Open execution fullscreen"
                      onClick={() => navigate(`/execution/${selectedExecInfo().execId}`)}
                    >
                      <ExternalLink class="h-3.5 w-3.5" />
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="btn btn-ghost btn-sm"
                    title={panelCollapsed() ? 'Expand output panel' : 'Collapse output panel'}
                    onClick={() => setPanelCollapsed((c) => !c)}
                  >
                    <Show when={panelCollapsed()} fallback={<ChevronDown class="h-3.5 w-3.5" />}>
                      <ChevronUp class="h-3.5 w-3.5" />
                    </Show>
                  </button>
                  <button
                    type="button"
                    class="btn btn-ghost btn-sm"
                    title="Close panel"
                    onClick={() => setSelectedStepId(null)}
                  >
                    <X class="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>

              {/* Embedded OutputViewer */}
              <Show when={!panelCollapsed()}>
                <div class="min-h-0 flex-1 overflow-hidden p-2">
                  <Show
                    when={selectedExecInfo().execId !== null}
                    fallback={
                      <div
                        class="flex h-full items-center justify-center text-xs italic"
                        style={{ color: 'var(--text-muted)' }}
                      >
                        No executions for this step yet.
                      </div>
                    }
                  >
                    <OutputViewer executionId={selectedExecInfo().execId} compact={true} />
                  </Show>
                </div>
              </Show>
            </div>
          )}
        </Show>
      </div>

      {/* Reused Execute Flow modal */}
      <FlowRunModal
        open={execModalOpen()}
        flow={flow()}
        projectId={flow()?.project_id ?? null}
        onStarted={(newRunId) => {
          setExecModalOpen(false);
          navigate(`/flow-run/${newRunId}`);
        }}
        onClose={() => setExecModalOpen(false)}
      />
    </div>
  );
}

export default FlowViewerScreen;
