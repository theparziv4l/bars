import { createSignal } from 'solid-js';

const ROUTES = [
  { name: 'dashboard', pattern: /^\/$/ },
  { name: 'project', pattern: /^\/project\/(\d+)\/?$/, keys: ['id'], numeric: true },
  { name: 'host', pattern: /^\/host\/(\d+)\/?$/, keys: ['id'], numeric: true },
  { name: 'flow-run', pattern: /^\/flow-run\/([^/]+)\/?$/, keys: ['id'] },
  { name: 'library', pattern: /^\/library\/?$/ },
  { name: 'flow-edit', pattern: /^\/library\/flow\/(\d+)\/?$/, keys: ['id'], numeric: true },
  { name: 'group', pattern: /^\/library\/group\/(\d+)\/?$/, keys: ['id'], numeric: true },
  { name: 'search', pattern: /^\/search\/?$/ },
  { name: 'execution', pattern: /^\/execution\/(\d+)\/?$/, keys: ['id'], numeric: true },
  { name: 'settings', pattern: /^\/settings\/?$/ },
];

function parsePath(rawPath) {
  const path = (rawPath || '/').split('?')[0].split('#')[0] || '/';
  for (const r of ROUTES) {
    const m = path.match(r.pattern);
    if (!m) continue;
    const params = {};
    if (r.keys) {
      r.keys.forEach((k, idx) => {
        const val = decodeURIComponent(m[idx + 1]);
        params[k] = r.numeric ? Number(val) : val;
      });
    }
    return { path, name: r.name, params };
  }
  return { path, name: 'dashboard', params: {} };
}

let seenPath = location.pathname;
let prevPath = null;
let openTabHint = null;

function trackNav(nextPath) {
  if (seenPath !== nextPath) {
    prevPath = seenPath;
    seenPath = nextPath;
  }
}

const [nav, setNav] = createSignal(parsePath(location.pathname));

if (typeof window !== 'undefined') {
  window.addEventListener('popstate', () => {
    const next = parsePath(location.pathname);
    trackNav(next.path);
    setNav(next);
  });
}

export { nav };

export function navigate(path, opts = {}) {
  if (opts && opts.openTab) {
    openTabHint = opts.openTab;
  }
  const target = path || '/';
  if (opts && opts.replace) {
    history.replaceState(null, '', target);
  } else if (location.pathname !== target) {
    history.pushState(null, '', target);
  }
  const next = parsePath(target);
  trackNav(next.path);
  setNav(next);
}

export function back(fallback = '/') {
  navigate(prevPath || fallback);
}

export function consumeOpenTab() {
  const t = openTabHint;
  openTabHint = null;
  return t;
}

export function sectionOf(name) {
  switch (name) {
    case 'dashboard':
    case 'project':
    case 'host':
    case 'flow-run':
      return 'dashboard';
    case 'library':
    case 'flow-edit':
    case 'group':
      return 'library';
    case 'search':
    case 'execution':
      return 'search';
    case 'settings':
      return 'settings';
    default:
      return 'dashboard';
  }
}

export function titleOf(name) {
  switch (name) {
    case 'dashboard':
      return 'Dashboard';
    case 'library':
    case 'flow-edit':
    case 'group':
      return 'Library';
    case 'search':
      return 'Search';
    case 'execution':
      return 'Execution';
    case 'settings':
      return 'Settings';
    case 'project':
    case 'host':
    case 'flow-run':
      return 'Project';
    default:
      return 'Dashboard';
  }
}
