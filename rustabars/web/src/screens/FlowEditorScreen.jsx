import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  ChevronDown,
  ChevronRight,
  LayoutGrid,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  Save,
  Search,
  Trash2,
  X,
} from 'lucide-solid';
import FlowCanvas from '../components/FlowCanvas';
import Confirm from '../components/Confirm.jsx';
import { checklistsApi, flowsApi } from '../lib/api.js';
import { nav, navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import { copyText } from '../lib/clipboard.js';

const NODE_WIDTH = 250;
const AUTO_X = 250;
const AUTO_Y = 50;
const AUTO_STEP_Y = 150;
const STAGE_COL_X = 320;
const STAGE_ROW_Y = 150;
const PREVIEW_CHARS = 50;

const PLACEHOLDER_RE = /\{(\w+)\}/g;
const EDGE_REF_RE = /^\{(\d+)\.(\w+)\}$/;

const TARGET_MODE_OPTIONS = [
  { value: 'inherit', label: 'Inherit (from flow)' },
  { value: 'single', label: 'Single Host' },
  { value: 'all', label: 'All Project Hosts' },
  { value: 'filtered', label: 'Filtered by Tags' },
];

const ON_FAILURE_OPTIONS = [
  { value: 'stop', label: 'Stop' },
  { value: 'continue', label: 'Continue' },
  { value: 'skip_remaining', label: 'Skip Remaining' },
];

function cloneValue(v) {
  if (v === undefined) return undefined;
  try {
    return JSON.parse(JSON.stringify(v));
  } catch {
    return v;
  }
}

function asObject(v) {
  if (v && typeof v === 'object' && !Array.isArray(v)) return cloneValue(v);
  if (typeof v === 'string') {
    try {
      const parsed = JSON.parse(v);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) return parsed;
    } catch {
      return {};
    }
  }
  return {};
}

function placeholders(command) {
  const out = [];
  const text = String(command || '');
  PLACEHOLDER_RE.lastIndex = 0;
  let m;
  while ((m = PLACEHOLDER_RE.exec(text)) !== null) {
    if (!out.includes(m[1])) out.push(m[1]);
  }
  return out;
}

function outputNames(outputRegex) {
  const out = ['stdout'];
  const obj = asObject(outputRegex);
  for (const key of Object.keys(obj)) {
    if (key !== 'stdout') out.push(key);
  }
  return out;
}

function preview(command) {
  const text = String(command || '');
  const chars = Array.from(text);
  if (chars.length > PREVIEW_CHARS) {
    return `${chars.slice(0, PREVIEW_CHARS).join('')}...`;
  }
  return text;
}

function splitTags(text) {
  return String(text || '')
    .split(',')
    .map((t) => t.trim())
    .filter(Boolean);
}

/**
 * Matches src/ui/flow_editor.rs::parse_edge_mapping.
 * `{stage.var}` or `{source: "{stage.var}", parser}` -> { stage, source_var, parser }.
 * Anything else (item names, literals, multi-placeholder values, extra keys) is preserved verbatim (F1).
 */
function parseEdgeMapping(v) {
  let expr = null;
  let parser = null;
  if (typeof v === 'string') {
    expr = v;
  } else if (v && typeof v === 'object' && !Array.isArray(v)) {
    const keys = Object.keys(v);
    if (!keys.every((k) => k === 'source' || k === 'parser')) return null;
    if (typeof v.source !== 'string') return null;
    expr = v.source;
    if (typeof v.parser === 'string' && v.parser.length > 0) {
      parser = v.parser;
    }
  } else {
    return null;
  }
  const m = EDGE_REF_RE.exec(expr);
  if (!m) return null;
  return { stage: Number(m[1]), source_var: m[2], parser };
}

function mappingValue(depth, m) {
  const source = `{${depth}.${m.source_var}}`;
  if (m.parser && m.parser.trim().length > 0) {
    return { source, parser: m.parser.trim() };
  }
  return source;
}

function parseTimeout(text) {
  const trimmed = String(text ?? '').trim();
  if (trimmed === '') return { ok: true, value: null };
  if (!/^\d+$/.test(trimmed)) return { ok: false, error: 'Timeout must be a whole number of seconds, 1 or more' };
  const n = Number(trimmed);
  if (!Number.isSafeInteger(n) || n < 1) {
    return { ok: false, error: 'Timeout must be a whole number of seconds, 1 or more' };
  }
  return { ok: true, value: n };
}

function edgeKey(from, to) {
  return `${from}->${to}`;
}

/**
 * Longest-path depth per node (Kahn), matching src/flows/mod.rs::depths.
 * Nodes participating in or downstream of a cycle stay in `cycleIds`.
 */
function computeDepths(nodeIds, edgeList) {
  const idSet = new Set(nodeIds);
  const indegree = new Map();
  const next = new Map();
  const depth = new Map();
  for (const id of nodeIds) {
    indegree.set(id, 0);
    next.set(id, []);
    depth.set(id, 0);
  }
  for (const e of edgeList) {
    if (!idSet.has(e.from) || !idSet.has(e.to)) continue;
    next.get(e.from).push(e.to);
    indegree.set(e.to, indegree.get(e.to) + 1);
  }
  const queue = [];
  for (const id of nodeIds) {
    if (indegree.get(id) === 0) queue.push(id);
  }
  const seen = new Set();
  while (queue.length > 0) {
    const id = queue.shift();
    seen.add(id);
    const d = depth.get(id);
    for (const j of next.get(id)) {
      if (d + 1 > depth.get(j)) depth.set(j, d + 1);
      const rem = indegree.get(j) - 1;
      indegree.set(j, rem);
      if (rem === 0) queue.push(j);
    }
  }
  const depthMap = new Map();
  const cycleIds = new Set();
  for (const id of nodeIds) {
    if (seen.has(id)) {
      depthMap.set(id, depth.get(id));
    } else {
      cycleIds.add(id);
    }
  }
  return { depthMap, cycleIds };
}

function formatPreservedValue(v) {
  if (typeof v === 'string') return v;
  try {
    return JSON.stringify(v);
  } catch {
    return String(v);
  }
}

export function FlowEditorScreen() {
  const flowId = () => Number(nav().params.id);

  let nextLocalId = 1;
  let loadSeq = 0;
  let canvasApi = null;

  const [loading, setLoading] = createSignal(true);
  const [loadError, setLoadError] = createSignal(null);
  const [saving, setSaving] = createSignal(false);
  const [saveError, setSaveError] = createSignal(null);

  const [flow, setFlow] = createSignal(null);
  const [flowName, setFlowName] = createSignal('');
  const [flowDescription, setFlowDescription] = createSignal('');
  const [savedMeta, setSavedMeta] = createSignal({ name: '', description: '' });

  const [nodes, setNodes] = createSignal([]);
  const [edges, setEdges] = createSignal([]);
  const [mappings, setMappings] = createSignal({});
  const [dirty, setDirty] = createSignal(false);

  const [selectedNodeId, setSelectedNodeId] = createSignal(null);
  const [selectedEdgeId, setSelectedEdgeId] = createSignal(null);

  const [paletteOpen, setPaletteOpen] = createSignal(true);
  const [paletteGroups, setPaletteGroups] = createSignal([]);
  const [paletteSearch, setPaletteSearch] = createSignal('');
  const [collapsedGroups, setCollapsedGroups] = createSignal(new Set());

  const [confirmLeaveOpen, setConfirmLeaveOpen] = createSignal(false);

  // Per-edge draft mapping inputs keyed by edgeId
  const [mappingDrafts, setMappingDrafts] = createSignal({});
  const [mappingErrors, setMappingErrors] = createSignal({});

  const graphInfo = createMemo(() => {
    const ids = nodes().map((n) => n.id);
    return computeDepths(ids, edges());
  });

  const cycleNames = createMemo(() => {
    const cIds = graphInfo().cycleIds;
    if (cIds.size === 0) return [];
    return nodes()
      .filter((n) => cIds.has(n.id))
      .map((n) => n.name);
  });

  const nodeById = createMemo(() => {
    const m = new Map();
    for (const n of nodes()) m.set(n.id, n);
    return m;
  });

  const selectedNode = createMemo(() => {
    const id = selectedNodeId();
    if (id == null) return null;
    return nodeById().get(id) || null;
  });

  const selectedEdge = createMemo(() => {
    const id = selectedEdgeId();
    if (id == null) return null;
    return edges().find((e) => e.id === id) || null;
  });

  const nodeEdges = createMemo(() => {
    const id = selectedNodeId();
    if (id == null) return { incoming: [], outgoing: [] };
    const list = edges();
    return {
      incoming: list.filter((e) => e.to === id),
      outgoing: list.filter((e) => e.from === id),
    };
  });

  const canvasNodes = createMemo(() =>
    nodes().map((n) => ({
      id: n.id,
      x: n.x,
      y: n.y,
      width: NODE_WIDTH,
      data: n,
    }))
  );

  const canvasEdges = createMemo(() => {
    const map = mappings();
    const selId = selectedEdgeId();
    return edges().map((e) => {
      const count = (map[e.id] || []).length;
      return {
        id: e.id,
        from: e.from,
        to: e.to,
        selected: selId === e.id,
        label: count > 0 ? `${count} map${count === 1 ? '' : 's'}` : '',
      };
    });
  });

  const filteredPalette = createMemo(() => {
    const q = paletteSearch().trim().toLowerCase();
    const groups = paletteGroups();
    if (!q) return groups;
    const out = [];
    for (const entry of groups) {
      const gName = String(entry.group?.name || '').toLowerCase();
      const groupMatches = gName.includes(q);
      const items = (entry.items || []).filter((iv) => {
        if (groupMatches) return true;
        const name = String(iv.item?.name || '').toLowerCase();
        const cmd = String(iv.item?.command_template || '').toLowerCase();
        return name.includes(q) || cmd.includes(q);
      });
      if (items.length > 0 || groupMatches) {
        out.push({ ...entry, items });
      }
    }
    return out;
  });

  async function loadPalette(projectId) {
    try {
      const groups = await checklistsApi.listGroups(projectId ?? null);
      const cleaned = (Array.isArray(groups) ? groups : [])
        .filter((entry) => entry.group && !entry.group.is_trashed)
        .map((entry) => ({
          ...entry,
          items: (entry.items || []).filter((iv) => iv.item && !iv.item.is_trashed),
        }));
      setPaletteGroups(cleaned);
    } catch (err) {
      toast.error(`Failed to load checklist items: ${err.message || err}`);
    }
  }

  async function loadFlow(id) {
    const seq = ++loadSeq;
    setLoading(true);
    setLoadError(null);
    setSaveError(null);
    try {
      const detail = await flowsApi.get(id);
      if (seq !== loadSeq) return;
      const loadedFlow = detail.flow;
      const stepPairs = Array.isArray(detail.steps) ? detail.steps : [];

      const stages = new Map();
      const builtNodes = [];
      let autoY = AUTO_Y;

      for (const pair of stepPairs) {
        const s = pair.step;
        const item = pair.item;
        const localId = nextLocalId++;
        const order = Number(s.order_index ?? 0);
        if (!stages.has(order)) stages.set(order, []);
        stages.get(order).push(localId);

        const pos = asObject(s.ui_position);
        let x;
        let y;
        if (typeof pos.x === 'number' && Number.isFinite(pos.x)) {
          x = pos.x;
          y = typeof pos.y === 'number' && Number.isFinite(pos.y) ? pos.y : 0;
        } else {
          x = AUTO_X;
          y = autoY;
          autoY += AUTO_STEP_Y;
        }

        const tf = asObject(s.target_filter);
        const tagsText = Array.isArray(tf.tags)
          ? tf.tags.filter((t) => typeof t === 'string').join(', ')
          : '';

        builtNodes.push({
          id: localId,
          x,
          y,
          item_id: item.id,
          name: item.name,
          command: item.command_template || '',
          outputs: outputNames(item.output_regex),
          inputs: placeholders(item.command_template || ''),
          target_mode: s.target_mode || 'inherit',
          tags: tagsText,
          target_filter: tf,
          on_failure: s.on_failure || 'stop',
          condition: s.condition || '',
          timeout: s.timeout_override != null ? String(s.timeout_override) : '',
          preserved: {},
        });
      }

      const builtEdges = [];
      const edgeSeen = new Set();
      const addEdge = (from, to) => {
        if (from === to) return;
        const key = edgeKey(from, to);
        if (!edgeSeen.has(key)) {
          edgeSeen.add(key);
          builtEdges.push({ id: key, from, to });
        }
      };

      const builtMappings = {};
      for (let i = 0; i < stepPairs.length; i++) {
        const s = stepPairs[i].step;
        const targetId = builtNodes[i].id;
        const inputMap = asObject(s.input_mapping);
        for (const [varName, v] of Object.entries(inputMap)) {
          const parsed = parseEdgeMapping(v);
          const sources = parsed
            ? (stages.get(parsed.stage) || []).filter((srcId) => srcId !== targetId)
            : [];
          if (parsed && sources.length > 0) {
            for (const srcId of sources) {
              addEdge(srcId, targetId);
              const k = edgeKey(srcId, targetId);
              if (!builtMappings[k]) builtMappings[k] = [];
              builtMappings[k].push({
                target_var: varName,
                source_var: parsed.source_var,
                parser: parsed.parser,
              });
            }
          } else {
            builtNodes[i].preserved[varName] = cloneValue(v);
          }
        }
      }

      const def = asObject(loadedFlow.flow_definition);
      if (Array.isArray(def.edges)) {
        for (const e of def.edges) {
          if (!e || typeof e.source !== 'number' || typeof e.target !== 'number') continue;
          const srcs = stages.get(e.source) || [];
          const tgts = stages.get(e.target) || [];
          for (const sId of srcs) {
            for (const tId of tgts) {
              if (sId !== tId) addEdge(sId, tId);
            }
          }
        }
      }

      setFlow(loadedFlow);
      setFlowName(loadedFlow.name || '');
      setFlowDescription(loadedFlow.description || '');
      setSavedMeta({ name: loadedFlow.name || '', description: loadedFlow.description || '' });
      setNodes(builtNodes);
      setEdges(builtEdges);
      setMappings(builtMappings);
      setMappingDrafts({});
      setMappingErrors({});
      setSelectedNodeId(null);
      setSelectedEdgeId(null);
      setDirty(false);
      await loadPalette(loadedFlow.project_id ?? null);
    } catch (err) {
      if (seq !== loadSeq) return;
      setLoadError(err.message || 'Failed to load flow');
      toast.error(err.message || 'Failed to load flow');
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  }

  createEffect(() => {
    const id = flowId();
    if (!Number.isFinite(id) || id <= 0) return;
    loadFlow(id);
  });

  function backDestination() {
    const f = flow();
    if (f && f.project_id != null) {
      return { path: `/project/${f.project_id}`, opts: { openTab: 'flows' } };
    }
    return { path: '/library', opts: {} };
  }

  function handleBack() {
    if (dirty()) {
      setConfirmLeaveOpen(true);
      return;
    }
    const dest = backDestination();
    navigate(dest.path, dest.opts);
  }

  function confirmLeave() {
    setConfirmLeaveOpen(false);
    const dest = backDestination();
    navigate(dest.path, dest.opts);
  }

  function updateNode(id, patch) {
    setNodes((prev) => prev.map((n) => (n.id === id ? { ...n, ...patch } : n)));
    setDirty(true);
  }

  function handleMoveNode(id, x, y) {
    const nid = Number(id);
    setNodes((prev) => prev.map((n) => (n.id === nid ? { ...n, x, y } : n)));
    setDirty(true);
  }

  function handleSelectNode(id) {
    const nid = id == null ? null : Number(id);
    setSelectedNodeId(nid);
    if (nid != null) {
      setSelectedEdgeId(null);
    }
  }

  function handleSelectEdge(edge) {
    if (!edge) {
      setSelectedEdgeId(null);
      return;
    }
    const eid = typeof edge === 'object' ? edge.id : edge;
    setSelectedEdgeId(eid);
    setSelectedNodeId(null);
  }

  function handleConnect(fromId, toId) {
    const from = Number(fromId);
    const to = Number(toId);
    if (from === to) {
      toast.error('Cannot connect a step to itself');
      return;
    }
    const key = edgeKey(from, to);
    if (edges().some((e) => e.id === key)) {
      toast.info('Connection already exists');
      return;
    }
    setEdges((prev) => [...prev, { id: key, from, to }]);
    setDirty(true);
    setSaveError(null);
    setSelectedEdgeId(key);
    setSelectedNodeId(null);
  }

  function deleteNode(id) {
    const removedEdges = edges().filter((e) => e.from === id || e.to === id);
    const removedKeys = new Set(removedEdges.map((e) => e.id));
    setNodes((prev) => prev.filter((n) => n.id !== id));
    setEdges((prev) => prev.filter((e) => !removedKeys.has(e.id)));
    if (removedKeys.size > 0) {
      setMappings((prev) => {
        const next = { ...prev };
        for (const k of removedKeys) delete next[k];
        return next;
      });
    }
    if (selectedNodeId() === id) setSelectedNodeId(null);
    if (selectedEdgeId() && removedKeys.has(selectedEdgeId())) setSelectedEdgeId(null);
    setDirty(true);
    setSaveError(null);
  }

  function deleteEdge(id) {
    setEdges((prev) => prev.filter((e) => e.id !== id));
    setMappings((prev) => {
      const next = { ...prev };
      delete next[id];
      return next;
    });
    if (selectedEdgeId() === id) setSelectedEdgeId(null);
    setDirty(true);
    setSaveError(null);
  }

  function addStepFromPalette(itemView) {
    const item = itemView.item;
    const id = nextLocalId++;
    const existing = nodes();
    let x = AUTO_X;
    let y = AUTO_Y;
    if (canvasApi && typeof canvasApi.getCenter === 'function') {
      const center = canvasApi.getCenter();
      if (center && Number.isFinite(center.x) && Number.isFinite(center.y)) {
        const jitter = (existing.length % 5) * 18;
        x = Math.round(center.x - NODE_WIDTH / 2 + jitter);
        y = Math.round(center.y - 44 + jitter);
      }
    } else if (existing.length > 0) {
      const maxY = existing.reduce((acc, n) => Math.max(acc, n.y), AUTO_Y - AUTO_STEP_Y);
      y = maxY + AUTO_STEP_Y;
    }

    const newNode = {
      id,
      x,
      y,
      item_id: item.id,
      name: item.name,
      command: item.command_template || '',
      outputs: outputNames(item.output_regex),
      inputs: placeholders(item.command_template || ''),
      target_mode: 'inherit',
      tags: '',
      target_filter: {},
      on_failure: 'stop',
      condition: '',
      timeout: '',
      preserved: {},
    };
    setNodes((prev) => [...prev, newNode]);
    setSelectedNodeId(id);
    setSelectedEdgeId(null);
    setDirty(true);
    setSaveError(null);
  }

  function handleAutoLayout() {
    const list = nodes();
    if (list.length === 0) return;
    const { depthMap, cycleIds } = graphInfo();
    let maxDepth = 0;
    for (const d of depthMap.values()) {
      if (d > maxDepth) maxDepth = d;
    }
    const cols = new Map();
    for (const n of list) {
      const col = cycleIds.has(n.id) ? maxDepth + 1 : (depthMap.get(n.id) ?? 0);
      if (!cols.has(col)) cols.set(col, []);
      cols.get(col).push(n);
    }
    const positions = new Map();
    const sortedCols = Array.from(cols.keys()).sort((a, b) => a - b);
    for (const col of sortedCols) {
      const colNodes = cols.get(col).slice().sort((a, b) => a.y - b.y || a.id - b.id);
      colNodes.forEach((n, rowIdx) => {
        positions.set(n.id, {
          x: 80 + col * STAGE_COL_X,
          y: 60 + rowIdx * STAGE_ROW_Y,
        });
      });
    }
    setNodes((prev) =>
      prev.map((n) => {
        const p = positions.get(n.id);
        return p ? { ...n, x: p.x, y: p.y } : n;
      })
    );
    setDirty(true);
    if (canvasApi && typeof canvasApi.fitView === 'function') {
      requestAnimationFrame(() => canvasApi.fitView());
    }
  }

  function getDraft(eid, srcNode) {
    const cur = mappingDrafts()[eid];
    if (cur) return cur;
    return {
      source_var: srcNode?.outputs?.[0] || 'stdout',
      target_var: '',
      parser: '',
    };
  }

  function updateDraft(eid, srcNode, patch) {
    setMappingDrafts((prev) => {
      const cur = prev[eid] || {
        source_var: srcNode?.outputs?.[0] || 'stdout',
        target_var: '',
        parser: '',
      };
      return { ...prev, [eid]: { ...cur, ...patch } };
    });
    setMappingErrors((prev) => {
      if (!prev[eid]) return prev;
      const next = { ...prev };
      delete next[eid];
      return next;
    });
  }

  function addMapping(eid, srcNode) {
    const draft = getDraft(eid, srcNode);
    const sourceVar = String(draft.source_var || '').trim();
    const targetVar = String(draft.target_var || '').trim();
    const parserText = String(draft.parser || '').trim();

    if (!sourceVar || !targetVar) {
      setMappingErrors((prev) => ({
        ...prev,
        [eid]: 'Choose a source output and target input variable.',
      }));
      return;
    }
    if (parserText.length > 0) {
      try {
        // Validate regex syntax locally before saving.
        new RegExp(parserText);
      } catch (err) {
        const msg = `Parser regex is invalid: ${err.message}`;
        setMappingErrors((prev) => ({ ...prev, [eid]: msg }));
        toast.error(msg);
        return;
      }
    }

    const entry = {
      target_var: targetVar,
      source_var: sourceVar,
      parser: parserText.length > 0 ? parserText : null,
    };

    setMappings((prev) => {
      const list = (prev[eid] || []).slice();
      const existingIdx = list.findIndex((m) => m.target_var === targetVar);
      if (existingIdx !== -1) {
        list[existingIdx] = entry;
      } else {
        list.push(entry);
      }
      return { ...prev, [eid]: list };
    });
    setMappingDrafts((prev) => ({
      ...prev,
      [eid]: {
        source_var: srcNode?.outputs?.[0] || 'stdout',
        target_var: '',
        parser: '',
      },
    }));
    setDirty(true);
  }

  function removeMapping(eid, idx) {
    setMappings((prev) => {
      const list = (prev[eid] || []).slice();
      list.splice(idx, 1);
      return { ...prev, [eid]: list };
    });
    setDirty(true);
  }

  async function handleSave() {
    if (saving()) return;
    const f = flow();
    if (!f) return;
    setSaveError(null);

    const trimmedName = flowName().trim();
    if (!trimmedName || trimmedName.length > 255) {
      const msg = 'Flow name must be 1 to 255 characters.';
      setSaveError(msg);
      toast.error(msg);
      return;
    }

    const nodeList = nodes();
    const edgeList = edges();
    const map = mappings();
    const { depthMap, cycleIds } = graphInfo();

    if (cycleIds.size > 0) {
      const names = nodeList
        .filter((n) => cycleIds.has(n.id))
        .map((n) => n.name)
        .join(', ');
      const msg = `Connections form a cycle through: ${names}. Remove one before saving.`;
      setSaveError(msg);
      toast.error(msg);
      return;
    }

    const stepsPayload = [];
    for (const n of nodeList) {
      const t = parseTimeout(n.timeout);
      if (!t.ok) {
        const msg = `Timeout of "${n.name}": ${t.error}`;
        setSaveError(msg);
        setSelectedNodeId(n.id);
        setSelectedEdgeId(null);
        toast.error(msg);
        return;
      }

      // F1: start with preserved non-edge input mappings verbatim, then overlay edge mappings.
      const inputMapping = cloneValue(n.preserved) || {};
      for (const e of edgeList) {
        if (e.to !== n.id) continue;
        const srcDepth = depthMap.get(e.from) ?? 0;
        const edgeMaps = map[e.id] || [];
        for (const m of edgeMaps) {
          inputMapping[m.target_var] = mappingValue(srcDepth, m);
        }
      }

      const targetFilter = cloneValue(n.target_filter) || {};
      if (n.target_mode === 'filtered') {
        targetFilter.tags = splitTags(n.tags);
      }

      const cond = n.condition.trim();
      stepsPayload.push({
        checklist_item_id: n.item_id,
        input_mapping: inputMapping,
        condition: cond.length > 0 ? cond : null,
        on_failure: n.on_failure || 'stop',
        timeout_override: t.value,
        target_mode: n.target_mode || 'inherit',
        target_filter: targetFilter,
        ui_position: { x: Math.round(n.x), y: Math.round(n.y) },
      });
    }

    const indexById = new Map();
    nodeList.forEach((n, idx) => indexById.set(n.id, idx));
    const edgesPayload = edgeList
      .filter((e) => indexById.has(e.from) && indexById.has(e.to))
      .map((e) => [indexById.get(e.from), indexById.get(e.to)]);

    const meta = savedMeta();
    const trimmedDesc = flowDescription().trim();
    const metaChanged = trimmedName !== meta.name || trimmedDesc !== meta.description;

    setSaving(true);
    try {
      await flowsApi.saveGraph(f.id, stepsPayload, edgesPayload);
      if (metaChanged) {
        await flowsApi.update(f.id, {
          name: trimmedName,
          description: trimmedDesc.length > 0 ? trimmedDesc : null,
        });
      }
      toast.info('Flow saved');
      await loadFlow(f.id);
    } catch (err) {
      const msg = err.message || 'Failed to save flow';
      setSaveError(msg);
      toast.error(msg);
    } finally {
      setSaving(false);
    }
  }

  function togglePaletteGroup(gid) {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(gid)) next.delete(gid);
      else next.add(gid);
      return next;
    });
  }

  function handleKeyDown(e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      handleSave();
      return;
    }
    if (e.key !== 'Delete' && e.key !== 'Backspace') return;
    if (confirmLeaveOpen()) return;
    const tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || e.target?.isContentEditable) {
      return;
    }
    if (selectedEdgeId() != null) {
      e.preventDefault();
      deleteEdge(selectedEdgeId());
    } else if (selectedNodeId() != null) {
      e.preventDefault();
      deleteNode(selectedNodeId());
    }
  }

  onMount(() => {
    window.addEventListener('keydown', handleKeyDown);
  });

  onCleanup(() => {
    window.removeEventListener('keydown', handleKeyDown);
  });

  function renderEdgeMappingEditor(edge) {
    const src = () => nodeById().get(edge.from);
    const dst = () => nodeById().get(edge.to);
    const list = () => mappings()[edge.id] || [];
    const draft = () => getDraft(edge.id, src());
    const errText = () => mappingErrors()[edge.id] || '';
    const datalistId = () => `flow-target-inputs-${edge.id}`;
    const sourceOptions = () => {
      const opts = src()?.outputs ? src().outputs.slice() : ['stdout'];
      const cur = draft().source_var;
      if (cur && !opts.includes(cur)) opts.push(cur);
      return opts;
    };

    return (
      <div
        class="space-y-2.5 rounded border p-2.5 text-xs"
        style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
      >
        <div class="flex items-center justify-between gap-2">
          <div class="min-w-0 font-medium" style={{ color: 'var(--text)' }}>
            <span class="truncate">{src()?.name || `#${edge.from}`}</span>
            <ArrowRight class="mx-1 inline h-3 w-3" style={{ color: 'var(--text-muted)' }} />
            <span class="truncate">{dst()?.name || `#${edge.to}`}</span>
          </div>
          <button
            type="button"
            class="btn btn-ghost btn-sm p-1"
            style={{ color: 'var(--danger)' }}
            title="Delete connection"
            onClick={() => deleteEdge(edge.id)}
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>

        <div>
          <div class="mb-1 text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
            Source outputs (click to select)
          </div>
          <div class="flex flex-wrap gap-1">
            <For each={src()?.outputs || ['stdout']}>
              {(outName) => (
                <button
                  type="button"
                  class="rounded border px-1.5 py-0.5 font-mono text-[11px]"
                  style={{
                    'border-color': 'var(--success)',
                    color: 'var(--success)',
                    'background-color': 'var(--surface)',
                  }}
                  title="Select source output and copy name"
                  onClick={() => {
                    updateDraft(edge.id, src(), { source_var: outName });
                    copyText(outName).catch(() => {});
                    toast.info(`Selected & copied: ${outName}`);
                  }}
                >
                  {outName}
                </button>
              )}
            </For>
          </div>
        </div>

        <div>
          <div class="mb-1 text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
            Target inputs
          </div>
          <div class="flex flex-wrap gap-1">
            <Show
              when={(dst()?.inputs || []).length > 0}
              fallback={<span style={{ color: 'var(--text-muted)' }}>none</span>}
            >
              <For each={dst()?.inputs || []}>
                {(inName) => (
                  <button
                    type="button"
                    class="rounded border px-1.5 py-0.5 font-mono text-[11px]"
                    style={{
                      'border-color': 'var(--accent)',
                      color: 'var(--accent)',
                      'background-color': 'var(--surface)',
                    }}
                    title="Use as target variable"
                    onClick={() => updateDraft(edge.id, src(), { target_var: inName })}
                  >
                    {inName}
                  </button>
                )}
              </For>
            </Show>
          </div>
        </div>

        <div class="space-y-1">
          <div class="text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
            Current mappings ({list().length})
          </div>
          <Show
            when={list().length > 0}
            fallback={<div style={{ color: 'var(--text-muted)' }}>No mappings</div>}
          >
            <For each={list()}>
              {(m, idx) => (
                <div
                  class="rounded border px-2 py-1"
                  style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface)' }}
                >
                  <div class="flex items-center justify-between gap-1">
                    <div class="min-w-0 font-mono text-[11px]">
                      <span style={{ color: 'var(--success)' }}>{m.source_var}</span>
                      <span class="mx-1" style={{ color: 'var(--text-muted)' }}>
                        &rarr;
                      </span>
                      <span style={{ color: 'var(--accent)' }}>{m.target_var}</span>
                    </div>
                    <button
                      type="button"
                      class="btn btn-ghost btn-sm p-0.5"
                      title="Remove mapping"
                      style={{ color: 'var(--danger)' }}
                      onClick={() => removeMapping(edge.id, idx())}
                    >
                      <X class="h-3 w-3" />
                    </button>
                  </div>
                  <Show when={m.parser}>
                    <div class="mt-0.5 truncate font-mono text-[10px]" style={{ color: 'var(--warning)' }} title={m.parser}>
                      Parser: {m.parser}
                    </div>
                  </Show>
                </div>
              )}
            </For>
          </Show>
        </div>

        <div class="space-y-1.5 border-t pt-2" style={{ 'border-color': 'var(--border)' }}>
          <div class="text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
            Add mapping
          </div>
          <div class="grid grid-cols-2 gap-1.5">
            <select
              class="input font-mono text-xs"
              value={draft().source_var}
              onChange={(e) => updateDraft(edge.id, src(), { source_var: e.currentTarget.value })}
              aria-label="Source output"
            >
              <For each={sourceOptions()}>{(o) => <option value={o}>{o}</option>}</For>
            </select>
            <input
              type="text"
              class="input font-mono text-xs"
              list={datalistId()}
              placeholder="target_var"
              value={draft().target_var}
              onInput={(e) => updateDraft(edge.id, src(), { target_var: e.currentTarget.value })}
              aria-label="Target variable"
            />
            <datalist id={datalistId()}>
              <For each={dst()?.inputs || []}>{(inp) => <option value={inp} />}</For>
            </datalist>
          </div>
          <input
            type="text"
            class="input font-mono text-xs"
            placeholder="Parser regex (optional) e.g. \d+\.\d+\.\d+\.\d+"
            value={draft().parser}
            onInput={(e) => updateDraft(edge.id, src(), { parser: e.currentTarget.value })}
            aria-label="Parser regex"
          />
          <Show when={errText()}>
            <div class="text-[11px]" style={{ color: 'var(--danger)' }}>
              {errText()}
            </div>
          </Show>
          <button
            type="button"
            class="btn btn-sm w-full"
            onClick={() => addMapping(edge.id, src())}
          >
            <Plus class="h-3.5 w-3.5" />
            Add Mapping
          </button>
        </div>
      </div>
    );
  }

  function renderNodeCard(cNode) {
    const n = () => cNode.data;
    const isSelected = () => selectedNodeId() === cNode.id;
    const isCycle = () => graphInfo().cycleIds.has(cNode.id);
    const stage = () => graphInfo().depthMap.get(cNode.id);

    return (
      <div
        class="relative select-none rounded border text-xs"
        style={{
          width: `${NODE_WIDTH}px`,
          'background-color': 'var(--surface)',
          'border-color': isCycle()
            ? 'var(--danger)'
            : isSelected()
              ? 'var(--accent)'
              : 'var(--border)',
          'box-shadow': isSelected() ? '0 0 0 1px var(--accent)' : 'none',
        }}
      >
        {/* Input pin handle */}
        <div
          data-pin="in"
          data-node-id={cNode.id}
          title="Input pin"
          class="absolute top-1/2 -left-2 h-3.5 w-3.5 -translate-y-1/2 rounded-full border-2 cursor-crosshair"
          style={{
            'background-color': 'var(--surface)',
            'border-color': 'var(--accent)',
          }}
        />

        {/* Output pin handle */}
        <div
          data-pin="out"
          data-node-id={cNode.id}
          title="Drag to connect to another step"
          class="absolute top-1/2 -right-2 h-3.5 w-3.5 -translate-y-1/2 rounded-full border-2 cursor-crosshair"
          style={{
            'background-color': 'var(--accent)',
            'border-color': 'var(--surface)',
          }}
        />

        <div
          class="flex items-start justify-between gap-1.5 border-b px-2.5 py-1.5"
          style={{
            'border-color': 'var(--border)',
            'background-color': 'var(--surface-2)',
          }}
        >
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-1.5">
              <span
                class="shrink-0 rounded px-1 py-0.5 font-mono text-[10px] font-semibold tabular-nums"
                style={{
                  'background-color': isCycle() ? 'var(--danger)' : 'var(--accent)',
                  color: '#ffffff',
                }}
                title={isCycle() ? 'Part of a dependency cycle' : `Stage ${stage() ?? 0}`}
              >
                {isCycle() ? '!' : `S${stage() ?? 0}`}
              </span>
              <span class="truncate font-semibold" style={{ color: 'var(--text)' }} title={n().name}>
                {n().name}
              </span>
            </div>
            <Show when={n().target_mode && n().target_mode !== 'inherit'}>
              <div class="mt-0.5 text-[10px] font-medium" style={{ color: 'var(--purple)' }}>
                targets: {n().target_mode}
              </div>
            </Show>
          </div>
          <button
            type="button"
            class="btn btn-ghost btn-sm shrink-0 p-0.5"
            style={{ color: 'var(--text-muted)' }}
            title="Delete step"
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              deleteNode(cNode.id);
            }}
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>

        <div class="px-2.5 py-2">
          <div
            class="break-all font-mono text-[11px] leading-snug"
            style={{ color: 'var(--text-muted)' }}
            title={n().command}
          >
            {preview(n().command)}
          </div>
          <Show when={n().on_failure !== 'stop' || n().condition.trim() || Object.keys(n().preserved || {}).length > 0}>
            <div class="mt-1.5 flex flex-wrap gap-1">
              <Show when={n().on_failure !== 'stop'}>
                <span
                  class="rounded border px-1 py-0.5 text-[10px]"
                  style={{ 'border-color': 'var(--warning)', color: 'var(--warning)' }}
                >
                  {n().on_failure}
                </span>
              </Show>
              <Show when={n().condition.trim()}>
                <span
                  class="rounded border px-1 py-0.5 font-mono text-[10px]"
                  style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                >
                  if
                </span>
              </Show>
              <Show when={Object.keys(n().preserved || {}).length > 0}>
                <span
                  class="rounded border px-1 py-0.5 text-[10px]"
                  style={{ 'border-color': 'var(--border)', color: 'var(--text-muted)' }}
                  title="Preserved non-edge input mappings (F1)"
                >
                  +{Object.keys(n().preserved).length} map
                </span>
              </Show>
            </div>
          </Show>
        </div>
      </div>
    );
  }

  return (
    <div class="-m-3 flex h-[calc(100%+1.5rem)] min-h-[480px] flex-col overflow-hidden">
      {/* Top toolbar */}
      <div
        class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-3 py-2"
        style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface)' }}
      >
        <div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <button type="button" class="btn btn-sm" onClick={handleBack}>
            <ArrowLeft class="h-3.5 w-3.5" />
            Back
          </button>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            title={paletteOpen() ? 'Hide step palette' : 'Show step palette'}
            onClick={() => setPaletteOpen((v) => !v)}
          >
            {paletteOpen() ? <PanelLeftClose class="h-4 w-4" /> : <PanelLeftOpen class="h-4 w-4" />}
          </button>

          <Show when={flow()}>
            <div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
              <input
                type="text"
                class="input w-48 font-semibold sm:w-64"
                value={flowName()}
                placeholder="Flow name"
                aria-label="Flow name"
                onInput={(e) => {
                  setFlowName(e.currentTarget.value);
                  setDirty(true);
                }}
              />
              <input
                type="text"
                class="input hidden min-w-[180px] flex-1 md:block"
                value={flowDescription()}
                placeholder="Description (optional)"
                aria-label="Flow description"
                onInput={(e) => {
                  setFlowDescription(e.currentTarget.value);
                  setDirty(true);
                }}
              />
            </div>
          </Show>

          <Show when={dirty()}>
            <span
              class="inline-flex shrink-0 items-center gap-1 rounded border px-2 py-0.5 text-xs font-medium"
              style={{
                'border-color': 'var(--warning)',
                color: 'var(--warning)',
                'background-color': 'var(--surface-2)',
              }}
            >
              <span class="h-1.5 w-1.5 rounded-full" style={{ 'background-color': 'var(--warning)' }} />
              Unsaved changes
            </span>
          </Show>
        </div>

        <div class="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            class="btn btn-sm"
            disabled={loading() || nodes().length === 0}
            onClick={handleAutoLayout}
            title="Arrange steps into topological stage columns"
          >
            <LayoutGrid class="h-3.5 w-3.5" />
            Auto-Layout
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm"
            disabled={loading() || saving() || !flow() || cycleNames().length > 0}
            onClick={handleSave}
          >
            <Save class="h-3.5 w-3.5" />
            {saving() ? 'Saving...' : 'Save'}
          </button>
        </div>
      </div>

      {/* Cycle or save validation banner */}
      <Show when={cycleNames().length > 0 || saveError()}>
        <div
          class="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5 text-xs"
          style={{
            'border-color': 'var(--danger)',
            color: 'var(--danger)',
            'background-color': 'var(--surface-2)',
          }}
        >
          <div class="flex items-center gap-1.5">
            <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
            <span>
              {cycleNames().length > 0
                ? `Connections form a cycle through: ${cycleNames().join(', ')}. Remove one before saving.`
                : saveError()}
            </span>
          </div>
          <Show when={saveError() && cycleNames().length === 0}>
            <button type="button" class="btn btn-ghost btn-sm p-0.5" onClick={() => setSaveError(null)}>
              <X class="h-3.5 w-3.5" />
            </button>
          </Show>
        </div>
      </Show>

      {/* Main content area */}
      <Show
        when={!loading()}
        fallback={
          <div class="flex flex-1 items-center justify-center text-sm" style={{ color: 'var(--text-muted)' }}>
            Loading flow...
          </div>
        }
      >
        <Show
          when={!loadError() && flow()}
          fallback={
            <div class="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-sm">
              <div style={{ color: 'var(--danger)' }}>{loadError() || 'Flow could not be loaded.'}</div>
              <div class="flex gap-2">
                <button type="button" class="btn btn-sm" onClick={() => navigate('/library')}>
                  Back to Library
                </button>
                <button type="button" class="btn btn-primary btn-sm" onClick={() => loadFlow(flowId())}>
                  Retry
                </button>
              </div>
            </div>
          }
        >
          <div class="flex min-h-0 flex-1 overflow-hidden">
            {/* Left palette */}
            <Show when={paletteOpen()}>
              <aside
                class="flex w-64 shrink-0 flex-col border-r"
                style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface)' }}
              >
                <div class="border-b px-2.5 py-2" style={{ 'border-color': 'var(--border)' }}>
                  <div class="mb-1.5 text-xs font-semibold" style={{ color: 'var(--text)' }}>
                    Add Steps
                  </div>
                  <div class="relative">
                    <Search
                      class="pointer-events-none absolute top-1/2 left-2 h-3.5 w-3.5 -translate-y-1/2"
                      style={{ color: 'var(--text-muted)' }}
                    />
                    <input
                      type="text"
                      class="input pl-7 text-xs"
                      placeholder="Search groups or items..."
                      value={paletteSearch()}
                      onInput={(e) => setPaletteSearch(e.currentTarget.value)}
                    />
                  </div>
                </div>

                <div class="min-h-0 flex-1 overflow-y-auto p-1.5">
                  <For each={filteredPalette()}>
                    {(entry) => {
                      const gid = () => entry.group.id;
                      const isCollapsed = () => !paletteSearch().trim() && collapsedGroups().has(gid());
                      return (
                        <div class="mb-1">
                          <button
                            type="button"
                            class="flex w-full items-center gap-1 rounded px-1.5 py-1 text-left text-xs font-semibold hover:opacity-80"
                            style={{ color: 'var(--text)', 'background-color': 'var(--surface-2)' }}
                            onClick={() => togglePaletteGroup(gid())}
                          >
                            {isCollapsed() ? (
                              <ChevronRight class="h-3.5 w-3.5 shrink-0" />
                            ) : (
                              <ChevronDown class="h-3.5 w-3.5 shrink-0" />
                            )}
                            <span class="min-w-0 flex-1 truncate">{entry.group.name}</span>
                            <span class="tabular-nums text-[10px]" style={{ color: 'var(--text-muted)' }}>
                              {entry.items.length}
                            </span>
                          </button>
                          <Show when={!isCollapsed()}>
                            <div class="mt-0.5 space-y-0.5 pl-1">
                              <For each={entry.items}>
                                {(iv) => (
                                  <div
                                    class="group flex cursor-pointer items-center gap-1.5 rounded px-1.5 py-1 text-xs hover:opacity-90"
                                    style={{ color: 'var(--text)' }}
                                    onClick={() => addStepFromPalette(iv)}
                                    title={iv.item.command_template}
                                  >
                                    <button
                                      type="button"
                                      class="btn btn-sm shrink-0 p-0.5"
                                      title="Add step to canvas"
                                      onClick={(e) => {
                                        e.stopPropagation();
                                        addStepFromPalette(iv);
                                      }}
                                    >
                                      <Plus class="h-3 w-3" />
                                    </button>
                                    <span class="min-w-0 flex-1 truncate">{iv.item.name}</span>
                                  </div>
                                )}
                              </For>
                              <Show when={entry.items.length === 0}>
                                <div class="px-2 py-1 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                                  No items
                                </div>
                              </Show>
                            </div>
                          </Show>
                        </div>
                      );
                    }}
                  </For>
                  <Show when={filteredPalette().length === 0}>
                    <div class="p-3 text-center text-xs" style={{ color: 'var(--text-muted)' }}>
                      No checklist items found.
                    </div>
                  </Show>
                </div>
              </aside>
            </Show>

            {/* Center canvas */}
            <div class="relative min-w-0 flex-1" style={{ 'background-color': 'var(--bg)' }}>
              <FlowCanvas
                nodes={canvasNodes()}
                edges={canvasEdges()}
                interactive={true}
                selectedNodeId={selectedNodeId()}
                selectedEdgeId={selectedEdgeId()}
                onSelectNode={handleSelectNode}
                onMoveNode={handleMoveNode}
                onConnect={handleConnect}
                onSelectEdge={handleSelectEdge}
                renderNode={renderNodeCard}
                apiRef={(api) => {
                  canvasApi = api;
                }}
              />
              <Show when={nodes().length === 0}>
                <div
                  class="pointer-events-none absolute inset-0 flex items-center justify-center text-sm"
                  style={{ color: 'var(--text-muted)' }}
                >
                  Add checklist items from the left palette to build this flow.
                </div>
              </Show>
            </div>

            {/* Right inspector */}
            <aside
              class="flex w-80 shrink-0 flex-col border-l"
              style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface)' }}
            >
              <div class="min-h-0 flex-1 space-y-4 overflow-y-auto p-3 text-xs">
                {/* Node Inspector */}
                <Show when={selectedNode()}>
                  {(n) => {
                    const timeoutCheck = () => parseTimeout(n().timeout);
                    const preservedEntries = () => Object.entries(n().preserved || {});
                    return (
                      <div class="space-y-3">
                        <div class="flex items-start justify-between gap-2 border-b pb-2" style={{ 'border-color': 'var(--border)' }}>
                          <div class="min-w-0">
                            <h3 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                              Step Properties
                            </h3>
                            <div class="truncate text-xs" style={{ color: 'var(--text-muted)' }}>
                              {n().name}
                            </div>
                          </div>
                          <button
                            type="button"
                            class="btn btn-danger btn-sm shrink-0"
                            title="Delete step"
                            onClick={() => deleteNode(n().id)}
                          >
                            <Trash2 class="h-3.5 w-3.5" />
                            Delete
                          </button>
                        </div>

                        <div class="space-y-2.5">
                          <label class="block space-y-1">
                            <span class="font-medium" style={{ color: 'var(--text-muted)' }}>
                              Target Mode
                            </span>
                            <select
                              class="input text-xs"
                              value={n().target_mode}
                              onChange={(e) => updateNode(n().id, { target_mode: e.currentTarget.value })}
                            >
                              <For each={TARGET_MODE_OPTIONS}>
                                {(opt) => <option value={opt.value}>{opt.label}</option>}
                              </For>
                            </select>
                          </label>

                          <Show when={n().target_mode === 'filtered'}>
                            <label class="block space-y-1">
                              <span class="font-medium" style={{ color: 'var(--text-muted)' }}>
                                Filter Tags (comma-separated)
                              </span>
                              <input
                                type="text"
                                class="input font-mono text-xs"
                                placeholder="e.g. web, linux"
                                value={n().tags}
                                onInput={(e) => updateNode(n().id, { tags: e.currentTarget.value })}
                              />
                            </label>
                          </Show>

                          <label class="block space-y-1">
                            <span class="font-medium" style={{ color: 'var(--text-muted)' }}>
                              On Failure
                            </span>
                            <select
                              class="input text-xs"
                              value={n().on_failure}
                              onChange={(e) => updateNode(n().id, { on_failure: e.currentTarget.value })}
                            >
                              <For each={ON_FAILURE_OPTIONS}>
                                {(opt) => <option value={opt.value}>{opt.label}</option>}
                              </For>
                            </select>
                          </label>

                          <label class="block space-y-1">
                            <span class="font-medium" style={{ color: 'var(--text-muted)' }}>
                              Condition
                            </span>
                            <input
                              type="text"
                              class="input font-mono text-xs"
                              placeholder='e.g. "{var}" == "x"'
                              value={n().condition}
                              onInput={(e) => updateNode(n().id, { condition: e.currentTarget.value })}
                            />
                          </label>

                          <label class="block space-y-1">
                            <span class="font-medium" style={{ color: 'var(--text-muted)' }}>
                              Timeout Override (seconds)
                            </span>
                            <input
                              type="text"
                              class="input font-mono text-xs"
                              placeholder="Item default"
                              value={n().timeout}
                              onInput={(e) => updateNode(n().id, { timeout: e.currentTarget.value })}
                            />
                            <Show when={!timeoutCheck().ok}>
                              <div class="text-[11px]" style={{ color: 'var(--danger)' }}>
                                {timeoutCheck().error}
                              </div>
                            </Show>
                          </label>
                        </div>

                        {/* Preserved non-edge input mappings (F1) */}
                        <Show when={preservedEntries().length > 0}>
                          <div class="space-y-1.5 border-t pt-2.5" style={{ 'border-color': 'var(--border)' }}>
                            <div class="font-semibold" style={{ color: 'var(--text)' }}>
                              Preserved Input Mappings ({preservedEntries().length})
                            </div>
                            <div class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                              Non-edge entries kept verbatim on save.
                            </div>
                            <div class="space-y-1">
                              <For each={preservedEntries()}>
                                {([k, v]) => (
                                  <div
                                    class="rounded border px-2 py-1 font-mono text-[11px]"
                                    style={{
                                      'border-color': 'var(--border)',
                                      'background-color': 'var(--surface-2)',
                                    }}
                                  >
                                    <span style={{ color: 'var(--accent)' }}>{k}</span>
                                    <span class="mx-1" style={{ color: 'var(--text-muted)' }}>
                                      =
                                    </span>
                                    <span class="break-all" style={{ color: 'var(--text)' }}>
                                      {formatPreservedValue(v)}
                                    </span>
                                  </div>
                                )}
                              </For>
                            </div>
                          </div>
                        </Show>

                        {/* Incoming / Outgoing connections with inline mapping editor */}
                        <div class="space-y-2 border-t pt-2.5" style={{ 'border-color': 'var(--border)' }}>
                          <div class="font-semibold" style={{ color: 'var(--text)' }}>
                            Step Connections ({nodeEdges().incoming.length + nodeEdges().outgoing.length})
                          </div>

                          <Show when={nodeEdges().incoming.length > 0}>
                            <div class="space-y-1.5">
                              <div class="text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
                                Incoming ({nodeEdges().incoming.length})
                              </div>
                              <For each={nodeEdges().incoming}>
                                {(edge) => renderEdgeMappingEditor(edge)}
                              </For>
                            </div>
                          </Show>

                          <Show when={nodeEdges().outgoing.length > 0}>
                            <div class="space-y-1.5">
                              <div class="text-[11px] font-medium" style={{ color: 'var(--text-muted)' }}>
                                Outgoing ({nodeEdges().outgoing.length})
                              </div>
                              <For each={nodeEdges().outgoing}>
                                {(edge) => renderEdgeMappingEditor(edge)}
                              </For>
                            </div>
                          </Show>

                          <Show when={nodeEdges().incoming.length === 0 && nodeEdges().outgoing.length === 0}>
                            <div class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                              No connections. Drag from an output pin to an input pin to wire steps.
                            </div>
                          </Show>
                        </div>
                      </div>
                    );
                  }}
                </Show>

                {/* Direct Edge Inspector */}
                <Show when={!selectedNode() && selectedEdge()}>
                  {(edge) => (
                    <div class="space-y-3">
                      <div class="flex items-center justify-between gap-2 border-b pb-2" style={{ 'border-color': 'var(--border)' }}>
                        <h3 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                          Variable Mapping
                        </h3>
                        <button
                          type="button"
                          class="btn btn-sm btn-ghost"
                          onClick={() => setSelectedEdgeId(null)}
                        >
                          All wires
                        </button>
                      </div>
                      {renderEdgeMappingEditor(edge())}
                    </div>
                  )}
                </Show>

                {/* Default empty selection: full connection list */}
                <Show when={!selectedNode() && !selectedEdge()}>
                  <div class="space-y-3">
                    <div class="border-b pb-2" style={{ 'border-color': 'var(--border)' }}>
                      <h3 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                        Connections ({edges().length})
                      </h3>
                      <p class="mt-0.5 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                        Select a step or wire to inspect properties and edit variable mappings.
                      </p>
                    </div>
                    <Show
                      when={edges().length > 0}
                      fallback={
                        <div class="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                          No connections yet.
                        </div>
                      }
                    >
                      <div class="space-y-1">
                        <For each={edges()}>
                          {(edge) => {
                            const count = () => (mappings()[edge.id] || []).length;
                            return (
                              <div
                                class="flex cursor-pointer items-center justify-between gap-1.5 rounded border px-2 py-1.5 hover:opacity-90"
                                style={{
                                  'border-color': 'var(--border)',
                                  'background-color': 'var(--surface-2)',
                                }}
                                onClick={() => handleSelectEdge(edge)}
                              >
                                <div class="min-w-0 flex-1 truncate">
                                  <span>{nodeById().get(edge.from)?.name || `#${edge.from}`}</span>
                                  <ArrowRight class="mx-1 inline h-3 w-3" style={{ color: 'var(--text-muted)' }} />
                                  <span>{nodeById().get(edge.to)?.name || `#${edge.to}`}</span>
                                </div>
                                <span
                                  class="shrink-0 rounded px-1 py-0.5 font-mono text-[10px] tabular-nums"
                                  style={{ 'background-color': 'var(--surface)', color: 'var(--text-muted)' }}
                                >
                                  {count()}
                                </span>
                                <button
                                  type="button"
                                  class="btn btn-ghost btn-sm shrink-0 p-0.5"
                                  style={{ color: 'var(--danger)' }}
                                  title="Delete connection"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    deleteEdge(edge.id);
                                  }}
                                >
                                  <Trash2 class="h-3 w-3" />
                                </button>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    </Show>
                  </div>
                </Show>
              </div>
            </aside>
          </div>
        </Show>
      </Show>

      <Confirm
        open={confirmLeaveOpen()}
        title="Unsaved changes"
        message="Unsaved changes will be lost. Leave anyway?"
        confirmLabel="Discard & Leave"
        danger={true}
        onConfirm={confirmLeave}
        onCancel={() => setConfirmLeaveOpen(false)}
      />
    </div>
  );
}

export default FlowEditorScreen;
