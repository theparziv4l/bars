import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show, untrack } from 'solid-js';
import { Maximize2, Minus, Plus } from 'lucide-solid';

const DEFAULT_NODE_W = 260;
const DEFAULT_NODE_H = 92;
const MIN_ZOOM = 0.25;
const MAX_ZOOM = 2.5;
const CLICK_THRESHOLD = 4;

let nextCanvasId = 1;

function clampZoom(z) {
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, z));
}

function cubicPath(x1, y1, x2, y2) {
  const dx = Math.abs(x2 - x1);
  const cp = x2 >= x1 ? Math.max(50, dx * 0.5) : Math.max(70, dx * 0.45);
  return {
    d: `M ${x1} ${y1} C ${x1 + cp} ${y1}, ${x2 - cp} ${y2}, ${x2} ${y2}`,
    // Midpoint at t = 0.5 on the cubic Bezier
    mx: 0.125 * x1 + 0.375 * (x1 + cp) + 0.375 * (x2 - cp) + 0.125 * x2,
    my: 0.5 * (y1 + y2),
  };
}

function arrayEqual(a, b) {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

export function FlowCanvas(props) {
  const canvasId = nextCanvasId++;
  const arrowDefaultId = `fc-${canvasId}-arrow`;
  const arrowSelectedId = `fc-${canvasId}-arrow-sel`;
  const arrowActiveId = `fc-${canvasId}-arrow-act`;

  let containerEl = null;
  let resizeObserver = null;
  const nodeEls = new Map();

  const [panX, setPanX] = createSignal(0);
  const [panY, setPanY] = createSignal(0);
  const [zoom, setZoom] = createSignal(1);
  const [nodeSizes, setNodeSizes] = createSignal({});
  const [connecting, setConnecting] = createSignal(null);
  const [hoverTargetId, setHoverTargetId] = createSignal(null);
  const [isPanning, setIsPanning] = createSignal(false);
  const [dragOverrides, setDragOverrides] = createSignal({});

  // Keyed ID lists so DOM nodes persist across x/y/data/status updates (preserves pointer capture & ResizeObserver).
  const nodeIds = createMemo(() => (props.nodes || []).map((n) => n.id), [], { equals: arrayEqual });
  const nodeMap = createMemo(() => {
    const m = new Map();
    for (const n of props.nodes || []) m.set(n.id, n);
    return m;
  });

  const edgeIds = createMemo(() => (props.edges || []).map((e) => e.id), [], { equals: arrayEqual });
  const edgeMap = createMemo(() => {
    const m = new Map();
    for (const e of props.edges || []) m.set(e.id, e);
    return m;
  });

  function nodePos(node) {
    const ov = dragOverrides()[node.id];
    return ov ? ov : { x: Number(node.x) || 0, y: Number(node.y) || 0 };
  }

  function nodeDims(node) {
    const measured = nodeSizes()[node.id];
    const width = measured?.w || Number(node.width) || DEFAULT_NODE_W;
    const height = measured?.h || DEFAULT_NODE_H;
    return { width, height };
  }

  function recordSize(id, el) {
    if (!el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    if (w <= 0 || h <= 0) return;
    setNodeSizes((prev) => {
      const cur = prev[id];
      if (cur && cur.w === w && cur.h === h) return prev;
      return { ...prev, [id]: { w, h } };
    });
  }

  function observeNode(id, el) {
    const prevEl = nodeEls.get(id);
    if (prevEl && resizeObserver) {
      resizeObserver.unobserve(prevEl);
    }
    if (!el) {
      nodeEls.delete(id);
      return;
    }
    nodeEls.set(id, el);
    recordSize(id, el);
    if (resizeObserver) {
      resizeObserver.observe(el);
    }
  }

  function screenToWorld(clientX, clientY) {
    if (!containerEl) return { x: 0, y: 0 };
    const rect = containerEl.getBoundingClientRect();
    const z = zoom();
    return {
      x: (clientX - rect.left - panX()) / z,
      y: (clientY - rect.top - panY()) / z,
    };
  }

  function zoomAt(nextZoomRaw, clientX, clientY) {
    if (!containerEl) return;
    const nextZoom = clampZoom(nextZoomRaw);
    const oldZoom = zoom();
    if (Math.abs(nextZoom - oldZoom) < 0.0001) return;
    const rect = containerEl.getBoundingClientRect();
    const cx = clientX !== undefined ? clientX - rect.left : rect.width / 2;
    const cy = clientY !== undefined ? clientY - rect.top : rect.height / 2;
    const worldX = (cx - panX()) / oldZoom;
    const worldY = (cy - panY()) / oldZoom;
    setZoom(nextZoom);
    setPanX(cx - worldX * nextZoom);
    setPanY(cy - worldY * nextZoom);
  }

  function fitView() {
    if (!containerEl) return;
    const list = props.nodes || [];
    if (list.length === 0) {
      setZoom(1);
      setPanX(0);
      setPanY(0);
      return;
    }
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const n of list) {
      const p = nodePos(n);
      const d = nodeDims(n);
      if (p.x < minX) minX = p.x;
      if (p.y < minY) minY = p.y;
      if (p.x + d.width > maxX) maxX = p.x + d.width;
      if (p.y + d.height > maxY) maxY = p.y + d.height;
    }
    const rect = containerEl.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const pad = 48;
    const bw = Math.max(1, maxX - minX);
    const bh = Math.max(1, maxY - minY);
    const nextZoom = clampZoom(Math.min(1.25, (rect.width - pad * 2) / bw, (rect.height - pad * 2) / bh));
    const cx = (minX + maxX) / 2;
    const cy = (minY + maxY) / 2;
    setZoom(nextZoom);
    setPanX(rect.width / 2 - cx * nextZoom);
    setPanY(rect.height / 2 - cy * nextZoom);
  }

  function getCenter() {
    if (!containerEl) return { x: 200, y: 100 };
    const rect = containerEl.getBoundingClientRect();
    const z = zoom();
    return {
      x: (rect.width / 2 - panX()) / z,
      y: (rect.height / 2 - panY()) / z,
    };
  }

  // Expose apiRef
  createEffect(() => {
    if (typeof props.apiRef === 'function') {
      props.apiRef({ fitView, getCenter });
    }
  });

  // Wheel zoom centered on cursor (non-passive to suppress page scroll)
  function onWheel(e) {
    e.preventDefault();
    const factor = Math.exp(-e.deltaY * 0.0015);
    zoomAt(zoom() * factor, e.clientX, e.clientY);
  }

  onMount(() => {
    if (typeof ResizeObserver !== 'undefined') {
      resizeObserver = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const id = entry.target.dataset.flowNodeId;
          if (!id) continue;
          const node = (props.nodes || []).find((n) => String(n.id) === id);
          if (node) recordSize(node.id, entry.target);
        }
      });
      for (const [id, el] of nodeEls.entries()) {
        recordSize(id, el);
        resizeObserver.observe(el);
      }
    }
    if (containerEl) {
      containerEl.addEventListener('wheel', onWheel, { passive: false });
    }
  });

  onCleanup(() => {
    if (resizeObserver) {
      resizeObserver.disconnect();
      resizeObserver = null;
    }
    if (containerEl) {
      containerEl.removeEventListener('wheel', onWheel);
    }
  });

  // Background panning (pointer capture)
  let panState = null;

  function beginPan(e, onClickWithoutDrag) {
    if (!containerEl) return;
    panState = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      originX: panX(),
      originY: panY(),
      moved: false,
      onClickWithoutDrag,
    };
    setIsPanning(true);
    try {
      containerEl.setPointerCapture(e.pointerId);
    } catch {
      // ignore if capture unsupported
    }
  }

  function handleCanvasPointerDown(e) {
    if (e.button !== 0 && e.button !== 1) return;
    // Ignore clicks originating on floating controls
    if (e.target.closest('[data-canvas-ui]')) return;
    const isPrimary = e.button === 0;
    beginPan(e, isPrimary ? () => props.onSelectNode?.(null) : null);
  }

  function handleCanvasPointerMove(e) {
    if (!panState || e.pointerId !== panState.pointerId) return;
    const dx = e.clientX - panState.startX;
    const dy = e.clientY - panState.startY;
    if (!panState.moved && Math.hypot(dx, dy) > CLICK_THRESHOLD) {
      panState.moved = true;
    }
    setPanX(panState.originX + dx);
    setPanY(panState.originY + dy);
  }

  function handleCanvasPointerUp(e) {
    if (!panState || e.pointerId !== panState.pointerId) return;
    const st = panState;
    panState = null;
    setIsPanning(false);
    try {
      containerEl?.releasePointerCapture(e.pointerId);
    } catch {
      // ignore
    }
    if (!st.moved && st.onClickWithoutDrag) {
      st.onClickWithoutDrag();
    }
  }

  // Node dragging (interactive) or click-vs-pan (read-only)
  let dragState = null;

  function handleNodePointerDown(id, e) {
    if (e.button === 1) {
      // Middle-click pans even on a node
      e.stopPropagation();
      beginPan(e, null);
      return;
    }
    if (e.button !== 0) return;
    if (e.target.closest('button, input, select, textarea, a, [data-no-drag], [data-pin]')) {
      return;
    }
    const node = nodeMap().get(id);
    if (!node) return;
    e.stopPropagation();

    if (!props.interactive) {
      // Read-only viewer: drag pans, plain click selects node
      beginPan(e, () => props.onSelectNode?.(id));
      return;
    }

    props.onSelectNode?.(id);
    const pos = nodePos(node);
    const el = e.currentTarget;
    dragState = {
      id,
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      originX: pos.x,
      originY: pos.y,
      el,
    };
    try {
      el.setPointerCapture(e.pointerId);
    } catch {
      // ignore
    }
  }

  function handleNodePointerMove(id, e) {
    if (!dragState || dragState.id !== id || e.pointerId !== dragState.pointerId) return;
    e.stopPropagation();
    const z = zoom();
    const nextX = Math.round((dragState.originX + (e.clientX - dragState.startX) / z) * 10) / 10;
    const nextY = Math.round((dragState.originY + (e.clientY - dragState.startY) / z) * 10) / 10;
    setDragOverrides((prev) => ({ ...prev, [id]: { x: nextX, y: nextY } }));
    props.onMoveNode?.(id, nextX, nextY);
  }

  function handleNodePointerUp(id, e) {
    if (!dragState || dragState.id !== id || e.pointerId !== dragState.pointerId) return;
    e.stopPropagation();
    const el = dragState.el;
    dragState = null;
    try {
      el?.releasePointerCapture(e.pointerId);
    } catch {
      // ignore
    }
    setDragOverrides((prev) => {
      if (!(id in prev)) return prev;
      const next = { ...prev };
      delete next[id];
      return next;
    });
  }

  // Output pin -> Input pin wiring
  let wireState = null;

  function findDropTargetId(clientX, clientY, fromId) {
    if (typeof document === 'undefined' || !document.elementsFromPoint) return null;
    const els = document.elementsFromPoint(clientX, clientY);
    for (const el of els) {
      const pin = el.closest?.('[data-pin="in"]');
      if (pin && pin.dataset.nodeId !== undefined) {
        const targetStr = pin.dataset.nodeId;
        const target = (props.nodes || []).find((n) => String(n.id) === targetStr);
        if (target && target.id !== fromId) return target.id;
      }
    }
    for (const el of els) {
      const nodeEl = el.closest?.('[data-flow-node-id]');
      if (nodeEl && nodeEl.dataset.flowNodeId !== undefined) {
        const targetStr = nodeEl.dataset.flowNodeId;
        const target = (props.nodes || []).find((n) => String(n.id) === targetStr);
        if (target && target.id !== fromId) return target.id;
      }
    }
    return null;
  }

  function handleOutputPinDown(fromId, e) {
    if (!props.interactive || e.button !== 0) return;
    const fromNode = nodeMap().get(fromId);
    if (!fromNode) return;
    e.stopPropagation();
    e.preventDefault();
    const p = nodePos(fromNode);
    const d = nodeDims(fromNode);
    const x1 = p.x + d.width;
    const y1 = p.y + d.height / 2;
    const pt = screenToWorld(e.clientX, e.clientY);
    const el = e.currentTarget;
    wireState = { fromId, pointerId: e.pointerId, el, x1, y1 };
    setConnecting({ fromId, x1, y1, x2: pt.x, y2: pt.y });
    setHoverTargetId(null);
    try {
      el.setPointerCapture(e.pointerId);
    } catch {
      // ignore
    }
  }

  function handleOutputPinMove(fromId, e) {
    if (!wireState || wireState.fromId !== fromId || e.pointerId !== wireState.pointerId) return;
    e.stopPropagation();
    const pt = screenToWorld(e.clientX, e.clientY);
    setConnecting({ fromId, x1: wireState.x1, y1: wireState.y1, x2: pt.x, y2: pt.y });
    setHoverTargetId(findDropTargetId(e.clientX, e.clientY, fromId));
  }

  function handleOutputPinUp(fromId, e) {
    if (!wireState || wireState.fromId !== fromId || e.pointerId !== wireState.pointerId) return;
    e.stopPropagation();
    const targetId = findDropTargetId(e.clientX, e.clientY, fromId);
    const el = wireState.el;
    wireState = null;
    setConnecting(null);
    setHoverTargetId(null);
    try {
      el?.releasePointerCapture(e.pointerId);
    } catch {
      // ignore
    }
    if (targetId !== null && targetId !== fromId) {
      props.onConnect?.(fromId, targetId);
    }
  }

  function handleEdgeClick(edge, e) {
    e.stopPropagation();
    props.onSelectEdge?.(edge);
  }

  function computeEdgeGeom(id) {
    const edge = edgeMap().get(id);
    if (!edge) return null;
    const from = nodeMap().get(edge.from);
    const to = nodeMap().get(edge.to);
    if (!from || !to) return null;
    const fp = nodePos(from);
    const fd = nodeDims(from);
    const tp = nodePos(to);
    const td = nodeDims(to);
    const x1 = fp.x + fd.width;
    const y1 = fp.y + fd.height / 2;
    const x2 = tp.x;
    const y2 = tp.y + td.height / 2;
    const bez = cubicPath(x1, y1, x2, y2);
    const selected = Boolean(edge.selected) || (props.selectedEdgeId != null && edge.id === props.selectedEdgeId);
    const active = edge.color === 'active' || edge.active;
    const stroke = selected ? 'var(--accent)' : active ? '#3b82f6' : edge.color || '#64748b';
    const marker = selected ? arrowSelectedId : active ? arrowActiveId : arrowDefaultId;
    return { edge, ...bez, selected, active, stroke, marker };
  }

  const previewGeom = createMemo(() => {
    const c = connecting();
    if (!c) return null;
    return cubicPath(c.x1, c.y1, c.x2, c.y2);
  });

  const gridStyle = createMemo(() => {
    const z = zoom();
    const step = 24 * z;
    const dotSize = Math.max(1, Math.min(2, z * 1.15));
    return {
      'background-color': 'var(--bg)',
      'background-image': `radial-gradient(circle, var(--border) ${dotSize}px, transparent ${dotSize}px)`,
      'background-size': `${step}px ${step}px`,
      'background-position': `${panX()}px ${panY()}px`,
      cursor: isPanning() ? 'grabbing' : 'grab',
    };
  });

  return (
    <div
      ref={(el) => { containerEl = el; }}
      class="relative h-full w-full overflow-hidden select-none"
      style={gridStyle()}
      onPointerDown={handleCanvasPointerDown}
      onPointerMove={handleCanvasPointerMove}
      onPointerUp={handleCanvasPointerUp}
      onPointerCancel={handleCanvasPointerUp}
    >
      {/* GPU-composited world layer */}
      <div
        style={{
          position: 'absolute',
          left: '0px',
          top: '0px',
          width: '0px',
          height: '0px',
          'transform-origin': '0 0',
          transform: `translate3d(${panX()}px, ${panY()}px, 0) scale(${zoom()})`,
          'will-change': 'transform',
        }}
      >
        {/* SVG edges layer */}
        <svg
          style={{
            position: 'absolute',
            left: '0px',
            top: '0px',
            width: '1px',
            height: '1px',
            overflow: 'visible',
            'pointer-events': 'none',
          }}
        >
          <defs>
            <marker
              id={arrowDefaultId}
              viewBox="0 0 10 10"
              refX="8.5"
              refY="5"
              markerWidth="6.5"
              markerHeight="6.5"
              orient="auto"
            >
              <path d="M 0 1 L 10 5 L 0 9 z" fill="#64748b" />
            </marker>
            <marker
              id={arrowSelectedId}
              viewBox="0 0 10 10"
              refX="8.5"
              refY="5"
              markerWidth="6.5"
              markerHeight="6.5"
              orient="auto"
            >
              <path d="M 0 1 L 10 5 L 0 9 z" fill="var(--accent)" />
            </marker>
            <marker
              id={arrowActiveId}
              viewBox="0 0 10 10"
              refX="8.5"
              refY="5"
              markerWidth="6.5"
              markerHeight="6.5"
              orient="auto"
            >
              <path d="M 0 1 L 10 5 L 0 9 z" fill="#3b82f6" />
            </marker>
          </defs>

          <For each={edgeIds()}>
            {(id) => {
              const g = createMemo(() => computeEdgeGeom(id));
              return (
                <Show when={g()}>
                  {(geom) => (
                    <g>
                      <path
                        d={geom().d}
                        fill="none"
                        stroke={geom().stroke}
                        stroke-width={geom().selected ? 2.75 : geom().active ? 2.5 : 2}
                        marker-end={`url(#${geom().marker})`}
                      />
                      <Show when={props.interactive || props.onSelectEdge}>
                        <path
                          d={geom().d}
                          fill="none"
                          stroke="transparent"
                          stroke-width="18"
                          style={{
                            'pointer-events': 'stroke',
                            cursor: 'pointer',
                          }}
                          onPointerDown={(e) => e.stopPropagation()}
                          onClick={(e) => handleEdgeClick(geom().edge, e)}
                        />
                      </Show>
                    </g>
                  )}
                </Show>
              );
            }}
          </For>

          {/* Live wire preview during pin drag */}
          <Show when={previewGeom()}>
            {(pg) => (
              <path
                d={pg().d}
                fill="none"
                stroke="var(--accent)"
                stroke-width="2.25"
                stroke-dasharray="6 4"
                marker-end={`url(#${arrowSelectedId})`}
              />
            )}
          </Show>
        </svg>

        {/* Edge label pills */}
        <For each={edgeIds()}>
          {(id) => {
            const g = createMemo(() => computeEdgeGeom(id));
            return (
              <Show when={g() && g().edge.label}>
                <button
                  type="button"
                  data-no-drag="true"
                  class="absolute rounded border px-1.5 py-0.5 text-[10px] font-medium whitespace-nowrap"
                  style={{
                    left: `${g().mx}px`,
                    top: `${g().my}px`,
                    transform: 'translate(-50%, -50%)',
                    'background-color': 'var(--surface)',
                    'border-color': g().selected ? 'var(--accent)' : 'var(--border)',
                    color: g().selected ? 'var(--accent)' : 'var(--text-muted)',
                    cursor: props.interactive || props.onSelectEdge ? 'pointer' : 'default',
                    'z-index': g().selected ? 25 : 15,
                  }}
                  onPointerDown={(e) => e.stopPropagation()}
                  onClick={(e) => handleEdgeClick(g().edge, e)}
                >
                  {g().edge.label}
                </button>
              </Show>
            );
          }}
        </For>

        {/* Node layer */}
        <For each={nodeIds()}>
          {(id) => {
            const node = createMemo(() => nodeMap().get(id));
            const nodeData = createMemo(() => node()?.data);
            const pos = createMemo(() => (node() ? nodePos(node()) : { x: 0, y: 0 }));
            const widthStyle = createMemo(() => {
              const n = node();
              const w = n && n.width ? Number(n.width) : DEFAULT_NODE_W;
              return `${w}px`;
            });
            const isSelected = createMemo(() => props.selectedNodeId != null && props.selectedNodeId === id);
            const isDropTarget = createMemo(() => hoverTargetId() != null && hoverTargetId() === id);
            const renderedContent = createMemo(() => {
              nodeData();
              const n = untrack(node);
              if (!n) return null;
              return props.renderNode ? props.renderNode(n) : (
                <div class="card px-3 py-2 text-xs">{String(id)}</div>
              );
            });

            onCleanup(() => {
              const el = nodeEls.get(id);
              if (el && resizeObserver) resizeObserver.unobserve(el);
              nodeEls.delete(id);
            });

            return (
              <Show when={node()}>
                {() => (
                  <div
                    ref={(el) => observeNode(id, el)}
                    data-flow-node-id={String(id)}
                    class="absolute"
                    style={{
                      left: '0px',
                      top: '0px',
                      width: widthStyle(),
                      transform: `translate3d(${pos().x}px, ${pos().y}px, 0)`,
                      'z-index': isSelected() ? 30 : 20,
                      cursor: props.interactive ? 'grab' : 'pointer',
                      outline: isDropTarget() ? '2px dashed var(--accent)' : 'none',
                      'outline-offset': '3px',
                      'border-radius': '6px',
                    }}
                    onPointerDown={(e) => handleNodePointerDown(id, e)}
                    onPointerMove={(e) => handleNodePointerMove(id, e)}
                    onPointerUp={(e) => handleNodePointerUp(id, e)}
                    onPointerCancel={(e) => handleNodePointerUp(id, e)}
                  >
                    {renderedContent()}

                    {/* Left input pin handle (interactive mode) */}
                    <Show when={props.interactive}>
                      <div
                        data-pin="in"
                        data-node-id={String(id)}
                        title="Input"
                        class="absolute top-1/2 -left-[7px] h-3.5 w-3.5 -translate-y-1/2 rounded-full border-2 transition-transform hover:scale-125"
                        style={{
                          'background-color': isDropTarget() ? 'var(--accent)' : 'var(--surface)',
                          'border-color': isDropTarget() ? 'var(--accent)' : 'var(--text-muted)',
                        }}
                      />
                    </Show>

                    {/* Right output pin handle (interactive mode) */}
                    <Show when={props.interactive}>
                      <div
                        data-pin="out"
                        data-node-id={String(id)}
                        title="Drag to connect"
                        class="absolute top-1/2 -right-[7px] h-3.5 w-3.5 -translate-y-1/2 cursor-crosshair rounded-full border-2 transition-transform hover:scale-125"
                        style={{
                          'background-color': connecting()?.fromId === id ? 'var(--accent)' : 'var(--surface)',
                          'border-color': 'var(--accent)',
                        }}
                        onPointerDown={(e) => handleOutputPinDown(id, e)}
                        onPointerMove={(e) => handleOutputPinMove(id, e)}
                        onPointerUp={(e) => handleOutputPinUp(id, e)}
                        onPointerCancel={(e) => handleOutputPinUp(id, e)}
                      />
                    </Show>
                  </div>
                )}
              </Show>
            );
          }}
        </For>
      </div>

      {/* Floating zoom controls */}
      <div
        data-canvas-ui="true"
        class="card absolute right-3 bottom-3 z-40 flex items-center gap-0.5 p-1"
        onPointerDown={(e) => e.stopPropagation()}
      >
        <button
          type="button"
          class="btn btn-ghost btn-sm"
          title="Zoom out"
          onClick={() => zoomAt(zoom() / 1.2)}
        >
          <Minus class="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          class="btn btn-ghost btn-sm tabular-nums min-w-[3.4rem]"
          title="Reset zoom to 100%"
          onClick={() => zoomAt(1)}
        >
          {`${Math.round(zoom() * 100)}%`}
        </button>
        <button
          type="button"
          class="btn btn-ghost btn-sm"
          title="Zoom in"
          onClick={() => zoomAt(zoom() * 1.2)}
        >
          <Plus class="h-3.5 w-3.5" />
        </button>
        <div class="mx-0.5 h-4 w-px" style={{ 'background-color': 'var(--border)' }} />
        <button
          type="button"
          class="btn btn-ghost btn-sm"
          title="Fit graph in view"
          onClick={fitView}
        >
          <Maximize2 class="h-3.5 w-3.5" />
          <span>Fit</span>
        </button>
      </div>
    </div>
  );
}

export default FlowCanvas;
