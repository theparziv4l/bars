import { createSignal } from 'solid-js';

const LIVE_CAP = 2 * 1024 * 1024;
const LIVE_SLACK = 256 * 1024;
const LIVE_MARKER = '\u2026 output truncated, full output after completion\n';
const TERMINAL = new Set(['completed', 'failed', 'timeout', 'cancelled']);

const [generation, setGeneration] = createSignal(0);
const [runningIds, setRunningIds] = createSignal(new Set());
const [connected, setConnected] = createSignal(false);

const liveBuffers = new Map();
const outputSubs = new Map();
const eventSubs = new Set();
const pendingOutput = new Map();

let ws = null;
let wantConnected = false;
let reconnectTimer = null;
let reconnectDelay = 500;
let rafId = null;

function appendLive(executionId, text) {
  let buf = liveBuffers.get(executionId) || '';
  const chunk = text.endsWith('\n') ? text : `${text}\n`;
  buf += chunk;
  if (buf.length > LIVE_CAP + LIVE_SLACK) {
    const body = buf.startsWith(LIVE_MARKER) ? LIVE_MARKER.length : 0;
    let cut = buf.length - LIVE_CAP;
    const nl = buf.indexOf('\n', cut);
    if (nl !== -1 && nl + 1 < buf.length) cut = nl + 1;
    buf = LIVE_MARKER + buf.slice(cut);
    if (body > 0 && buf.startsWith(LIVE_MARKER + LIVE_MARKER)) {
      buf = LIVE_MARKER + buf.slice(LIVE_MARKER.length * 2);
    }
  }
  liveBuffers.set(executionId, buf);
}

function flushOutput() {
  rafId = null;
  if (pendingOutput.size === 0) return;
  const snapshot = Array.from(pendingOutput.entries());
  pendingOutput.clear();
  for (const [execId, items] of snapshot) {
    for (const item of items) {
      appendLive(execId, item.text);
    }
    const subs = outputSubs.get(execId);
    if (subs && subs.size > 0) {
      for (const cb of subs) {
        try {
          cb(items);
        } catch (err) {
          console.error('output subscriber error', err);
        }
      }
    }
  }
}

function queueOutput(items) {
  if (!Array.isArray(items) || items.length === 0) return;
  for (const item of items) {
    const id = item.execution_id;
    let list = pendingOutput.get(id);
    if (!list) {
      list = [];
      pendingOutput.set(id, list);
    }
    list.push({ stderr: Boolean(item.stderr), text: item.text ?? item.line ?? '' });
  }
  if (rafId === null) {
    rafId = requestAnimationFrame(flushOutput);
  }
}

function notifyEvents(ev) {
  for (const cb of eventSubs) {
    try {
      cb(ev);
    } catch (err) {
      console.error('ws event subscriber error', err);
    }
  }
}

function handleMessage(raw) {
  let msg;
  try {
    msg = JSON.parse(raw);
  } catch {
    return;
  }
  if (!msg || typeof msg.type !== 'string') return;

  if (msg.type === 'hello') {
    const ids = new Set(Array.isArray(msg.running_ids) ? msg.running_ids : []);
    setRunningIds(ids);
    setGeneration((g) => g + 1);
    notifyEvents(msg);
    return;
  }

  if (msg.type === 'output_batch') {
    queueOutput(msg.items);
    return;
  }

  if (msg.type === 'execution_status') {
    const id = msg.execution_id;
    const status = String(msg.status || '').toLowerCase();
    setRunningIds((prev) => {
      const next = new Set(prev);
      if (TERMINAL.has(status)) {
        next.delete(id);
      } else if (status === 'pending' || status === 'running') {
        next.add(id);
      }
      return next;
    });
    if (TERMINAL.has(status)) {
      // Flush any queued lines for this run before dropping the live buffer
      if (pendingOutput.has(id)) {
        flushOutput();
      }
      liveBuffers.delete(id);
    }
    setGeneration((g) => g + 1);
    notifyEvents(msg);
    return;
  }

  // resync or any other domain event
  setGeneration((g) => g + 1);
  notifyEvents(msg);
}

function scheduleReconnect() {
  if (!wantConnected || reconnectTimer !== null) return;
  const delay = reconnectDelay;
  reconnectDelay = Math.min(reconnectDelay * 2, 10_000);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    if (wantConnected) openSocket();
  }, delay);
}

function openSocket() {
  if (ws && (ws.readyState === WebSocket.CONNECTING || ws.readyState === WebSocket.OPEN)) {
    return;
  }
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const socket = new WebSocket(`${proto}//${location.host}/ws`);
  ws = socket;

  socket.onopen = () => {
    reconnectDelay = 500;
    setConnected(true);
  };

  socket.onmessage = (ev) => {
    handleMessage(ev.data);
  };

  socket.onclose = () => {
    if (ws === socket) ws = null;
    setConnected(false);
    scheduleReconnect();
  };

  socket.onerror = () => {
    try {
      socket.close();
    } catch {
      // ignore
    }
  };
}

function connect() {
  wantConnected = true;
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  openSocket();
}

function disconnect() {
  wantConnected = false;
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
  pendingOutput.clear();
  if (ws) {
    const old = ws;
    ws = null;
    old.close();
  }
  setConnected(false);
}

function getLiveOutput(executionId) {
  return liveBuffers.get(Number(executionId)) || '';
}

function subscribeOutput(executionId, cb) {
  const id = Number(executionId);
  let subs = outputSubs.get(id);
  if (!subs) {
    subs = new Set();
    outputSubs.set(id, subs);
  }
  subs.add(cb);
  return () => {
    const cur = outputSubs.get(id);
    if (!cur) return;
    cur.delete(cb);
    if (cur.size === 0) outputSubs.delete(id);
  };
}

function subscribeEvents(cb) {
  eventSubs.add(cb);
  return () => {
    eventSubs.delete(cb);
  };
}

const liveStore = {
  generation,
  runningIds,
  connected,
  getLiveOutput,
  subscribeOutput,
  subscribeEvents,
  connect,
  disconnect,
};

export function useLive() {
  return liveStore;
}
