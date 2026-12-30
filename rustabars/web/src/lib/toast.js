import { createSignal } from 'solid-js';

export const TOAST_TTL = 4000;

const [toasts, setToasts] = createSignal([]);
const timers = new Map();
let nextId = 1;

function dismiss(id) {
  const timer = timers.get(id);
  if (timer !== undefined) {
    clearTimeout(timer);
    timers.delete(id);
  }
  setToasts((prev) => prev.filter((t) => t.id !== id));
}

function dismissAll() {
  for (const timer of timers.values()) {
    clearTimeout(timer);
  }
  timers.clear();
  setToasts([]);
}

function push(kind, message) {
  const id = nextId++;
  const text = String(message ?? '');
  setToasts((prev) => [...prev, { id, kind, message: text }]);
  const timer = setTimeout(() => dismiss(id), TOAST_TTL);
  timers.set(id, timer);
  return id;
}

export { toasts };

export const toast = {
  info: (msg) => push('info', msg),
  error: (msg) => push('error', msg),
  dismiss,
  dismissAll,
};
