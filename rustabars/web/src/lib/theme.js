import { createSignal } from 'solid-js';
import { uiApi } from './api.js';

const ZOOM_MIN = 0.5;
const ZOOM_MAX = 3.0;
const ZOOM_STEP = 0.1;

function clampZoom(z) {
  const n = Number(z);
  if (!Number.isFinite(n)) return 1.0;
  return Math.round(Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, n)) * 100) / 100;
}

function validTheme(t) {
  return t === 'dark' || t === 'light' || t === 'system' ? t : 'system';
}

const [theme, setThemeSignal] = createSignal('system');
const [zoom, setZoomSignal] = createSignal(1.0);

let mediaQuery = null;
let saveTimer = null;
let lookLoaded = false;
let shortcutsBound = false;

function applyTheme(t) {
  const prefersDark =
    typeof window !== 'undefined' &&
    window.matchMedia &&
    window.matchMedia('(prefers-color-scheme: dark)').matches;
  const isDark = t === 'dark' || (t === 'system' && prefersDark);
  document.documentElement.classList.toggle('dark', isDark);
}

function applyZoom(z) {
  document.documentElement.style.fontSize = `${14 * z}px`;
}

function scheduleSave() {
  if (!lookLoaded) return;
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    uiApi.setLook(theme(), zoom()).catch(() => {
      // ignore transient save errors
    });
  }, 200);
}

function onKeyDown(e) {
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
  if (e.key === '=' || e.key === '+') {
    e.preventDefault();
    zoomIn();
  } else if (e.key === '-' || e.key === '_') {
    e.preventDefault();
    zoomOut();
  } else if (e.key === '0') {
    e.preventDefault();
    resetZoom();
  }
}

export { theme, zoom };

export function setTheme(t) {
  const next = validTheme(t);
  setThemeSignal(next);
  applyTheme(next);
  scheduleSave();
}

export function setZoom(z) {
  const next = clampZoom(z);
  setZoomSignal(next);
  applyZoom(next);
  scheduleSave();
}

export function zoomIn() {
  setZoom(zoom() + ZOOM_STEP);
}

export function zoomOut() {
  setZoom(zoom() - ZOOM_STEP);
}

export function resetZoom() {
  setZoom(1.0);
}

export async function initLook() {
  if (typeof window !== 'undefined' && !mediaQuery && window.matchMedia) {
    mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
    mediaQuery.addEventListener('change', () => {
      if (theme() === 'system') applyTheme('system');
    });
  }
  if (!shortcutsBound && typeof window !== 'undefined') {
    window.addEventListener('keydown', onKeyDown);
    shortcutsBound = true;
  }

  applyTheme(theme());
  applyZoom(zoom());

  try {
    const res = await uiApi.getLook();
    if (res) {
      const t = validTheme(res.theme);
      const z = clampZoom(res.zoom);
      setThemeSignal(t);
      setZoomSignal(z);
      applyTheme(t);
      applyZoom(z);
    }
  } catch {
    // keep defaults if endpoint unavailable
  } finally {
    lookLoaded = true;
  }
}
