import { createEffect, createMemo, createSignal, For, onCleanup, onMount } from 'solid-js';

export function VirtualList(props) {
  let containerEl;
  const [scrollTop, setScrollTop] = createSignal(0);
  const [viewportHeight, setViewportHeight] = createSignal(400);

  const rowHeight = () => Math.max(1, Number(props.rowHeight) || 24);
  const overscan = () => Math.max(0, Number(props.overscan ?? 8));
  const items = () => props.items || [];
  const totalHeight = createMemo(() => items().length * rowHeight());

  const range = createMemo(() => {
    const len = items().length;
    if (len === 0) return { start: 0, end: 0 };
    const rh = rowHeight();
    const os = overscan();
    const start = Math.max(0, Math.floor(scrollTop() / rh) - os);
    const visible = Math.ceil(viewportHeight() / rh);
    const end = Math.min(len, start + visible + os * 2);
    return { start, end };
  });

  const visibleRows = createMemo(() => {
    const list = items();
    const { start, end } = range();
    const out = [];
    for (let i = start; i < end; i++) {
      out.push({ item: list[i], index: i });
    }
    return out;
  });

  function scrollToIndex(index) {
    if (!containerEl) return;
    const clamped = Math.max(0, Math.min(items().length - 1, index));
    containerEl.scrollTop = clamped * rowHeight();
    setScrollTop(containerEl.scrollTop);
  }

  function scrollToBottom() {
    if (!containerEl) return;
    containerEl.scrollTop = Math.max(0, totalHeight() - containerEl.clientHeight);
    setScrollTop(containerEl.scrollTop);
  }

  const handle = {
    scrollToIndex,
    scrollToBottom,
    getEl: () => containerEl,
  };

  createEffect(() => {
    if (typeof props.apiRef === 'function') {
      props.apiRef(handle);
    }
  });

  let resizeObserver;
  onMount(() => {
    if (!containerEl) return;
    setViewportHeight(containerEl.clientHeight || 400);
    if (typeof ResizeObserver !== 'undefined') {
      resizeObserver = new ResizeObserver((entries) => {
        for (const entry of entries) {
          setViewportHeight(entry.contentRect.height || 0);
        }
      });
      resizeObserver.observe(containerEl);
    }
  });

  onCleanup(() => {
    if (resizeObserver) resizeObserver.disconnect();
  });

  function onScroll(e) {
    setScrollTop(e.currentTarget.scrollTop);
    if (typeof props.onScroll === 'function') {
      props.onScroll(e);
    }
  }

  return (
    <div
      ref={(el) => {
        containerEl = el;
      }}
      class={`relative overflow-auto ${props.class || ''}`}
      style={props.style}
      onScroll={onScroll}
    >
      <div class="relative w-full" style={{ height: `${totalHeight()}px` }}>
        <For each={visibleRows()}>
          {(row) => (
            <div
              class="absolute top-0 left-0 right-0"
              style={{
                height: `${rowHeight()}px`,
                transform: `translateY(${row.index * rowHeight()}px)`,
              }}
            >
              {props.children(row.item, row.index)}
            </div>
          )}
        </For>
      </div>
    </div>
  );
}

export default VirtualList;
