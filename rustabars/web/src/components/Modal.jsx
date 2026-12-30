import { createEffect, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { X } from 'lucide-solid';

// Global LIFO modal stack so Escape closes ONLY the topmost open modal (F30).
const modalStack = [];
let keyBound = false;

function handleGlobalKeyDown(e) {
  if (e.key !== 'Escape' || modalStack.length === 0) return;
  const top = modalStack[modalStack.length - 1];
  if (top && typeof top.onClose === 'function') {
    e.preventDefault();
    e.stopPropagation();
    top.onClose();
  }
}

function ensureKeyListener() {
  if (!keyBound && typeof window !== 'undefined') {
    window.addEventListener('keydown', handleGlobalKeyDown, true);
    keyBound = true;
  }
}

const WIDTH_CLASSES = {
  sm: 'max-w-sm',
  md: 'max-w-lg',
  lg: 'max-w-2xl',
  xl: 'max-w-4xl',
  full: 'max-w-[95vw]',
};

export function Modal(props) {
  const token = {
    get onClose() {
      return props.onClose;
    },
  };

  createEffect(() => {
    if (props.open) {
      ensureKeyListener();
      if (!modalStack.includes(token)) {
        modalStack.push(token);
      }
    } else {
      const idx = modalStack.indexOf(token);
      if (idx !== -1) modalStack.splice(idx, 1);
    }
  });

  onCleanup(() => {
    const idx = modalStack.indexOf(token);
    if (idx !== -1) modalStack.splice(idx, 1);
  });

  const widthClass = () => WIDTH_CLASSES[props.width || 'md'] || WIDTH_CLASSES.md;

  return (
    <Show when={props.open}>
      <Portal>
        {/* Backdrop click intentionally does NOT close modal to avoid losing form input (F30). */}
        <div
          class="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
          role="dialog"
          aria-modal="true"
        >
          <div
            class={`card flex max-h-[90vh] w-full flex-col overflow-hidden ${widthClass()}`}
            style={{ 'background-color': 'var(--surface)', 'border-color': 'var(--border)' }}
          >
            <Show when={props.title !== undefined && props.title !== null}>
              <div
                class="flex shrink-0 items-center justify-between border-b px-4 py-2.5"
                style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
              >
                <h2 class="text-sm font-semibold" style={{ color: 'var(--text)' }}>
                  {props.title}
                </h2>
                <Show when={props.onClose}>
                  <button
                    type="button"
                    class="btn btn-ghost btn-sm p-1"
                    aria-label="Close"
                    onClick={() => props.onClose && props.onClose()}
                  >
                    <X class="h-4 w-4" />
                  </button>
                </Show>
              </div>
            </Show>

            <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3">{props.children}</div>

            <Show when={props.footer}>
              <div
                class="flex shrink-0 items-center justify-end gap-2 border-t px-4 py-2.5"
                style={{ 'border-color': 'var(--border)', 'background-color': 'var(--surface-2)' }}
              >
                {props.footer}
              </div>
            </Show>
          </div>
        </div>
      </Portal>
    </Show>
  );
}

export default Modal;
