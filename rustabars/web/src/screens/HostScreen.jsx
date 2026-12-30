import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import {
  ArrowLeft,
  Ban,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  Download,
  Eye,
  EyeOff,
  File,
  FileText,
  Folder,
  FolderOpen,
  HardDrive,
  KeyRound,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  Save,
  Search,
  Server,
  Shield,
  Sparkles,
  Terminal,
  Trash2,
  Upload,
  X,
} from 'lucide-solid';
import { filesApi, hostsApi, projectsApi } from '../lib/api.js';
import { useLive } from '../lib/ws.js';
import { copyText } from '../lib/clipboard.js';
import { nav, navigate } from '../lib/router.js';
import { toast } from '../lib/toast.js';
import Modal from '../components/Modal.jsx';
import Confirm from '../components/Confirm.jsx';
import StatusBadge from '../components/StatusBadge.jsx';
import VirtualList from '../components/VirtualList.jsx';
import OutputViewer from '../components/OutputViewer.jsx';

const TEXT_EXTENSIONS = new Set([
  'txt', 'xml', 'conf', 'ini', 'cfg', 'yaml', 'yml', 'json', 'log', 'md', 'csv',
  'bat', 'ps1', 'sh', 'py', 'html', 'htm', 'css', 'js', 'ts', 'toml', 'env',
  'properties', 'sql', 'rb', 'pl', 'php', 'java', 'c', 'h', 'cpp', 'hpp', 'cs',
  'go', 'rs', 'vbs', 'reg', 'inf', 'pol', 'psm1', 'psd1', 'cmd', 'jsx', 'tsx',
]);

const TREE_ROW_HEIGHT = 30;
const VIEWER_ROW_HEIGHT = 20;

function displayNameOf(h) {
  if (!h) return '';
  if (h.display_name) return h.display_name;
  for (const val of [h.hostname, h.fqdn, h.ip_address]) {
    if (val && String(val).trim()) return String(val).trim();
  }
  return `Host #${h.id}`;
}

function smbSigningOf(h) {
  const v = h?.extra_data?.smb_signing;
  if (v === true || v === 1 || String(v).toLowerCase() === 'true') return true;
  if (v === false || v === 0 || String(v).toLowerCase() === 'false') return false;
  return null;
}

function domainOf(h) {
  const d = h?.extra_data?.domain;
  return typeof d === 'string' && d.trim() ? d.trim() : '';
}

function extensionOf(name) {
  const s = String(name || '');
  const idx = s.lastIndexOf('.');
  if (idx === -1 || idx === s.length - 1) return '';
  return s.slice(idx + 1).toLowerCase();
}

function formatSize(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let val = n;
  let i = 0;
  while (val >= 1024 && i < units.length - 1) {
    val /= 1024;
    i++;
  }
  return i === 0 ? `${Math.round(val)} B` : `${val.toFixed(1)} ${units[i]}`;
}

function tagsArrayOf(tags) {
  if (Array.isArray(tags)) return tags.map((t) => String(t)).filter(Boolean);
  return [];
}

function arraysEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function parseNseScripts(service) {
  const scripts = service?.extra_data?.nse_scripts;
  if (!scripts || typeof scripts !== 'object' || Array.isArray(scripts)) return [];
  return Object.entries(scripts).map(([name, output]) => ({
    name,
    output: typeof output === 'string' ? output : JSON.stringify(output, null, 2),
  }));
}

function parseShares(data) {
  const list = Array.isArray(data?.shares) ? data.shares : [];
  return list.map((s) => ({
    id: s.id ?? null,
    name: s.name || '',
    kind: (s.type ? String(s.type) : 'smb').toUpperCase(),
    accessLevel: s.access_level || 'unknown',
    readable: Boolean(s.is_readable),
    writable: Boolean(s.is_writable),
    fileCount: Number(s.file_count || 0),
    comment: s.comment || '',
  }));
}

function isDirNode(node) {
  if (!node) return false;
  return node.type === 'directory' || node.type === 'share' || (node.children && typeof node.children === 'object');
}

function hasChildren(node) {
  return Boolean(node?.children && typeof node.children === 'object' && Object.keys(node.children).length > 0);
}

function nodeMatches(node, term) {
  if (!term) return true;
  const name = String(node?.name || '').toLowerCase();
  const reason = String(node?.interest_reason || '').toLowerCase();
  return name.includes(term) || reason.includes(term);
}

// Matches desktop hosts.rs: checks children and grandchildren names.
function hasMatchingChildren(node, term) {
  if (!node?.children || typeof node.children !== 'object') return false;
  const kids = Object.values(node.children);
  for (const child of kids) {
    if (String(child?.name || '').toLowerCase().includes(term)) return true;
    if (child?.children && typeof child.children === 'object') {
      for (const grand of Object.values(child.children)) {
        if (String(grand?.name || '').toLowerCase().includes(term)) return true;
      }
    }
  }
  return false;
}

function flattenTree(tree, term, onlyShare, openMap) {
  const out = [];
  if (!tree || typeof tree !== 'object') return out;
  const lc = String(term || '').trim().toLowerCase();

  function walk(node, depth, share, key, remoteDir, parentReadable, parentWritable) {
    if (lc && !nodeMatches(node, lc) && !hasMatchingChildren(node, lc)) {
      return;
    }
    const dir = isDirNode(node);
    const kids = hasChildren(node);
    const readable =
      node.is_readable !== undefined ? Boolean(node.is_readable) : parentReadable;
    const writable =
      node.is_writable !== undefined ? Boolean(node.is_writable) : parentWritable;
    const defaultOpen = depth < 2;
    const expanded = dir && kids && (openMap.has(key) ? openMap.get(key) : defaultOpen);

    out.push({
      node,
      depth,
      key,
      share,
      remoteDir,
      dir,
      hasKids: kids,
      expanded,
      readable,
      writable,
      isFile: !dir && node.id !== undefined && node.id !== null,
    });

    if (expanded && kids) {
      const entries = Object.entries(node.children);
      for (const [name, child] of entries) {
        const childRemote = remoteDir ? `${remoteDir}/${name}` : name;
        const childKey = `${key}\x01${name}`;
        walk(child, depth + 1, share, childKey, childRemote, readable, writable);
      }
    }
  }

  for (const [share, node] of Object.entries(tree)) {
    if (onlyShare && onlyShare !== share) continue;
    walk(
      node,
      0,
      share,
      share,
      '',
      Boolean(node?.is_readable),
      Boolean(node?.is_writable)
    );
  }
  return out;
}

function statusDotClass(status) {
  switch (String(status || '').toLowerCase()) {
    case 'completed':
      return 'bg-emerald-500';
    case 'failed':
      return 'bg-red-500';
    case 'running':
      return 'bg-blue-500';
    case 'timeout':
    case 'paused':
      return 'bg-amber-500';
    default:
      return 'bg-zinc-400';
  }
}

export function HostScreen() {
  const live = useLive();
  const hostId = createMemo(() => {
    const id = Number(nav().params.id);
    return Number.isFinite(id) && id > 0 ? id : null;
  });

  const [host, setHost] = createSignal(null);
  const [executions, setExecutions] = createSignal([]);
  const [timeline, setTimeline] = createSignal([]);
  const [loading, setLoading] = createSignal(false);
  const [loadError, setLoadError] = createSignal('');
  const [activeTab, setActiveTab] = createSignal('services');

  // Editable notes & tags.
  const [notesEdit, setNotesEdit] = createSignal('');
  const [tagsEdit, setTagsEdit] = createSignal([]);
  const [tagDraft, setTagDraft] = createSignal('');
  const [savingMeta, setSavingMeta] = createSignal(false);
  let metaSeededForId = null;

  // Delete & scope state.
  const [confirmDelete, setConfirmDelete] = createSignal(false);
  const [busyScope, setBusyScope] = createSignal(false);

  // Execution viewer modal.
  const [modalExecId, setModalExecId] = createSignal(null);

  // Add Service modal.
  const [addSvcOpen, setAddSvcOpen] = createSignal(false);
  const [svcPort, setSvcPort] = createSignal('');
  const [svcProto, setSvcProto] = createSignal('tcp');
  const [svcName, setSvcName] = createSignal('');
  const [svcProduct, setSvcProduct] = createSignal('');
  const [svcVersion, setSvcVersion] = createSignal('');
  const [svcState, setSvcState] = createSignal('open');
  const [svcSsl, setSvcSsl] = createSignal(false);
  const [svcBanner, setSvcBanner] = createSignal('');
  const [svcError, setSvcError] = createSignal('');
  const [svcBusy, setSvcBusy] = createSignal(false);

  // Host Script Scan modal.
  const [scanOpen, setScanOpen] = createSignal(false);
  const [scanSelectedServices, setScanSelectedServices] = createSignal([]);
  const [scanTiming, setScanTiming] = createSignal(4);
  const [scanExtraArgs, setScanExtraArgs] = createSignal('');
  const [scanError, setScanError] = createSignal('');
  const [scanBusy, setScanBusy] = createSignal(false);

  // Expanded NSE script rows.
  const [expandedScripts, setExpandedScripts] = createSignal(new Set());

  // Files (SMB) state.
  const [shares, setShares] = createSignal([]);
  const [tree, setTree] = createSignal({});
  const [treeLoading, setTreeLoading] = createSignal(false);
  const [selectedShare, setSelectedShare] = createSignal('');
  const [fileSearch, setFileSearch] = createSignal('');
  const [openNodes, setOpenNodes] = createSignal(new Map());
  const [selectedRow, setSelectedRow] = createSignal(null);
  const [selectedDetails, setSelectedDetails] = createSignal(null);
  const [detailsLoading, setDetailsLoading] = createSignal(false);
  const [fetchingFileId, setFetchingFileId] = createSignal(null);
  const [uploading, setUploading] = createSignal(false);

  // SMB credentials bar.
  const [credDomain, setCredDomain] = createSignal('');
  const [credUser, setCredUser] = createSignal('');
  const [credPass, setCredPass] = createSignal('');
  const [credSource, setCredSource] = createSignal('none');
  const [credDomainName, setCredDomainName] = createSignal('');
  const [showPass, setShowPass] = createSignal(false);
  const [savingCreds, setSavingCreds] = createSignal(false);
  let credsLoadedForId = null;

  // Upload target modal/picker.
  let hiddenFileInput;
  const [pendingUploadTarget, setPendingUploadTarget] = createSignal(null);
  const [uploadModalOpen, setUploadModalOpen] = createSignal(false);
  const [uploadShare, setUploadShare] = createSignal('');
  const [uploadRemoteDir, setUploadRemoteDir] = createSignal('');
  const [uploadPickedFile, setUploadPickedFile] = createSignal(null);

  // Text viewer modal.
  const [viewerOpen, setViewerOpen] = createSignal(false);
  const [viewerName, setViewerName] = createSignal('');
  const [viewerExt, setViewerExt] = createSignal('');
  const [viewerTruncated, setViewerTruncated] = createSignal(false);
  const [viewerLines, setViewerLines] = createSignal([]);
  const [viewerSearch, setViewerSearch] = createSignal('');
  const [viewerCopied, setViewerCopied] = createSignal(false);
  const [viewerLoading, setViewerLoading] = createSignal(false);

  let loadSeq = 0;
  let treeSeq = 0;
  let detailsSeq = 0;
  let prevHostId = null;

  async function loadHostData(id, opts = {}) {
    if (!id) return;
    const seq = ++loadSeq;
    if (!opts.silent) {
      setLoading(true);
      setLoadError('');
    }
    try {
      const res = await hostsApi.get(id);
      if (seq !== loadSeq) return;
      const h = res?.host || null;
      setHost(h);
      setExecutions(Array.isArray(res?.executions) ? res.executions : []);
      setLoadError('');
      if (h && metaSeededForId !== id) {
        metaSeededForId = id;
        setNotesEdit(h.notes || '');
        setTagsEdit(tagsArrayOf(h.tags));
        setTagDraft('');
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      setLoadError(err.message || 'Failed to load host');
      if (!opts.silent) setHost(null);
    } finally {
      if (seq === loadSeq && !opts.silent) setLoading(false);
    }
  }

  async function loadTimeline(id) {
    if (!id) return;
    try {
      const rows = await hostsApi.timeline(id, 500);
      setTimeline(Array.isArray(rows) ? rows : []);
    } catch {
      // non-fatal
    }
  }

  async function loadFiles(id, notifyRefresh = false) {
    if (!id) return;
    const seq = ++treeSeq;
    setTreeLoading(true);
    try {
      const [treeRes, sharesRes] = await Promise.all([
        filesApi.tree(id).catch(() => ({})),
        filesApi.shares(id).catch(() => ({ shares: [] })),
      ]);
      if (seq !== treeSeq) return;
      setTree(treeRes && typeof treeRes === 'object' ? treeRes : {});
      setShares(parseShares(sharesRes));
      if (notifyRefresh) toast.info('Shares refreshed');
    } catch (err) {
      if (seq !== treeSeq) return;
      if (notifyRefresh) toast.error(err.message || 'Failed to refresh shares');
    } finally {
      if (seq === treeSeq) setTreeLoading(false);
    }
  }

  async function loadSmbCreds(id) {
    if (!id) return;
    try {
      const res = await filesApi.smbCredentials(id);
      setCredDomain(res?.domain || '');
      setCredUser(res?.username || '');
      setCredPass(res?.password || '');
      setCredSource(res?.source || 'none');
      setCredDomainName(res?.domain_name || '');
      credsLoadedForId = id;
    } catch {
      // ignore
    }
  }

  async function loadFileDetails(fileId) {
    if (!fileId) {
      setSelectedDetails(null);
      return;
    }
    const seq = ++detailsSeq;
    setDetailsLoading(true);
    try {
      const res = await filesApi.details(fileId);
      if (seq !== detailsSeq) return;
      setSelectedDetails(res || null);
    } catch {
      if (seq !== detailsSeq) return;
      setSelectedDetails(null);
    } finally {
      if (seq === detailsSeq) setDetailsLoading(false);
    }
  }

  // Reset per-host state when navigating to a different host.
  createEffect(() => {
    const id = hostId();
    const isSameHost = id === prevHostId;
    if (!isSameHost) {
      prevHostId = id;
      metaSeededForId = null;
      credsLoadedForId = null;
      setHost(null);
      setExecutions([]);
      setTimeline([]);
      setTree({});
      setShares([]);
      setSelectedShare('');
      setFileSearch('');
      setOpenNodes(new Map());
      setSelectedRow(null);
      setSelectedDetails(null);
      setModalExecId(null);
      setExpandedScripts(new Set());
      setActiveTab('services');
    }
    live.generation();
    if (id) {
      loadHostData(id, { silent: isSameHost });
      loadTimeline(id);
      loadFiles(id);
      if (credsLoadedForId !== id) {
        loadSmbCreds(id);
      }
    }
  });

  // Meta (notes & tags) helpers.
  const metaDirty = createMemo(() => {
    const h = host();
    if (!h) return false;
    const origNotes = h.notes || '';
    const origTags = tagsArrayOf(h.tags);
    return notesEdit() !== origNotes || !arraysEqual(tagsEdit(), origTags);
  });

  function addTagChip(raw) {
    const parts = String(raw || '')
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    if (parts.length === 0) return;
    setTagsEdit((prev) => {
      const next = [...prev];
      for (const t of parts) {
        if (!next.includes(t)) next.push(t);
      }
      return next;
    });
    setTagDraft('');
  }

  function removeTagChip(tag) {
    setTagsEdit((prev) => prev.filter((t) => t !== tag));
  }

  async function handleSaveMeta() {
    const h = host();
    if (!h || savingMeta()) return;
    // Include any typed-but-unsubmitted tag draft.
    if (tagDraft().trim()) addTagChip(tagDraft());
    setSavingMeta(true);
    try {
      const res = await hostsApi.update(h.id, {
        notes: notesEdit(),
        tags: tagsEdit(),
      });
      if (res?.host) setHost(res.host);
      toast.info('Host notes & tags saved');
    } catch (err) {
      toast.error(err.message || 'Failed to save host changes');
    } finally {
      setSavingMeta(false);
    }
  }

  function handleResetMeta() {
    const h = host();
    if (!h) return;
    setNotesEdit(h.notes || '');
    setTagsEdit(tagsArrayOf(h.tags));
    setTagDraft('');
  }

  // Scope toggle.
  async function handleToggleExcluded() {
    const h = host();
    if (!h || busyScope()) return;
    setBusyScope(true);
    const nextExcluded = !h.excluded;
    try {
      const res = await hostsApi.update(h.id, { excluded: nextExcluded });
      if (res?.host) setHost(res.host);
      toast.info(nextExcluded ? 'Host excluded from scope' : 'Host returned to scope');
    } catch (err) {
      toast.error(err.message || 'Failed to update scope');
    } finally {
      setBusyScope(false);
    }
  }

  // Delete host.
  async function handleDeleteHost() {
    const h = host();
    setConfirmDelete(false);
    if (!h) return;
    const pid = h.project_id;
    try {
      await hostsApi.delete(h.id);
      toast.info('Host deleted');
      navigate(`/project/${pid}`, { openTab: 'assets' });
    } catch (err) {
      toast.error(err.message || 'Failed to delete host');
    }
  }

  // Add Service modal.
  function openAddService() {
    setSvcPort('');
    setSvcProto('tcp');
    setSvcName('');
    setSvcProduct('');
    setSvcVersion('');
    setSvcState('open');
    setSvcSsl(false);
    setSvcBanner('');
    setSvcError('');
    setAddSvcOpen(true);
  }

  async function handleAddService(e) {
    if (e) e.preventDefault();
    const h = host();
    if (!h) return;
    const portNum = Number(svcPort().trim());
    if (!Number.isInteger(portNum) || portNum < 0 || portNum > 65535) {
      setSvcError('Port must be an integer between 0 and 65535.');
      return;
    }
    setSvcBusy(true);
    setSvcError('');
    try {
      await hostsApi.addService(h.id, {
        port: portNum,
        protocol: svcProto(),
        name: svcName().trim() || undefined,
        product: svcProduct().trim() || undefined,
        version: svcVersion().trim() || undefined,
        state: svcState().trim() || 'open',
        ssl: svcSsl(),
        banner: svcBanner().trim() || undefined,
      });
      toast.info('Service added');
      setAddSvcOpen(false);
      await loadHostData(h.id, { silent: true });
    } catch (err) {
      setSvcError(err.message || 'Failed to add service');
    } finally {
      setSvcBusy(false);
    }
  }

  // Host Script Scan modal.
  const openServiceNames = createMemo(() => {
    const svcs = host()?.services || [];
    const seen = new Set();
    const names = [];
    for (const s of svcs) {
      if (s.state !== 'open') continue;
      const n = String(s.name || '').trim();
      if (!n) continue;
      const lc = n.toLowerCase();
      if (!seen.has(lc)) {
        seen.add(lc);
        names.push(n);
      }
    }
    return names.sort((a, b) => a.localeCompare(b));
  });

  const scanDisabledReason = createMemo(() => {
    const h = host();
    if (!h) return 'Host not loaded';
    if (h.excluded) return 'Host is excluded from scope — re-include it first';
    if (!h.services || h.services.length === 0) return 'Discover or add services first';
    return '';
  });

  function openScriptScanModal() {
    if (scanDisabledReason()) return;
    setScanSelectedServices([...openServiceNames()]);
    setScanTiming(4);
    setScanExtraArgs('');
    setScanError('');
    setScanOpen(true);
  }

  function toggleScanService(name) {
    setScanSelectedServices((prev) =>
      prev.includes(name) ? prev.filter((s) => s !== name) : [...prev, name]
    );
  }

  async function handleRunScriptScan(e) {
    if (e) e.preventDefault();
    const h = host();
    if (!h || scanBusy()) return;
    const timingNum = Number(scanTiming());
    if (!Number.isInteger(timingNum) || timingNum < 0 || timingNum > 5) {
      setScanError('Timing must be between 0 and 5.');
      return;
    }
    setScanBusy(true);
    setScanError('');
    try {
      const payload = {
        timing: timingNum,
        extra_args: scanExtraArgs().trim(),
      };
      const chosen = scanSelectedServices();
      if (chosen.length > 0 && chosen.length < openServiceNames().length) {
        payload.service_names = chosen;
      }
      if (openServiceNames().length > 0 && chosen.length === 0) {
        setScanError('Select at least one service to scan.');
        setScanBusy(false);
        return;
      }
      const res = await hostsApi.scriptScan(h.id, payload);
      toast.info('Script scan started');
      setScanOpen(false);
      await Promise.all([loadHostData(h.id, { silent: true }), loadTimeline(h.id)]);
      if (res?.execution_id) {
        setModalExecId(res.execution_id);
      }
    } catch (err) {
      setScanError(err.message || 'Failed to start script scan');
    } finally {
      setScanBusy(false);
    }
  }

  function toggleScriptRow(serviceId) {
    setExpandedScripts((prev) => {
      const next = new Set(prev);
      if (next.has(serviceId)) next.delete(serviceId);
      else next.add(serviceId);
      return next;
    });
  }

  // SMB credentials save to project.
  async function handleSaveSmbCreds() {
    const h = host();
    if (!h || savingCreds()) return;
    setSavingCreds(true);
    try {
      await projectsApi.saveSmbCredentials(h.project_id, {
        username: credUser(),
        password: credPass(),
        domain: credDomain(),
      });
      setCredSource(credUser().trim() ? 'project' : 'none');
      setCredDomainName('');
      toast.info('SMB credentials saved to project');
    } catch (err) {
      toast.error(err.message || 'Failed to save SMB credentials');
    } finally {
      setSavingCreds(false);
    }
  }

  // Flattened tree rows.
  const flatTreeRows = createMemo(() =>
    flattenTree(tree(), fileSearch(), selectedShare() || null, openNodes())
  );

  function toggleTreeNode(key) {
    setOpenNodes((prev) => {
      const next = new Map(prev);
      const row = flatTreeRows().find((r) => r.key === key);
      const currentlyOpen = row ? row.expanded : Boolean(prev.get(key));
      next.set(key, !currentlyOpen);
      return next;
    });
  }

  function handleSelectTreeRow(row) {
    setSelectedRow(row);
    if (row.isFile && row.node?.id) {
      loadFileDetails(row.node.id);
    } else {
      setSelectedDetails(null);
    }
  }

  function currentCredBody() {
    const u = credUser().trim();
    if (!u) return {};
    return {
      username: u,
      password: credPass(),
      domain: credDomain().trim(),
    };
  }

  async function handleFetchFile(row, details) {
    const h = host();
    if (!h || fetchingFileId() !== null) return;
    const fileId = details?.id ?? row?.node?.id;
    const share = details?.share_name ?? row?.share;
    let remotePath = '';
    if (details) {
      const dir = String(details.path || '').replace(/^\/+|\/+$/g, '');
      const name = String(details.name || '');
      remotePath = dir ? `${dir}/${name}` : name;
    } else if (row) {
      remotePath = row.remoteDir;
    }
    if (!share || !remotePath) {
      toast.error('Missing share or remote path');
      return;
    }
    setFetchingFileId(fileId ?? -1);
    try {
      // Credentials are sent in JSON body ONLY (never query string).
      await filesApi.fetch(h.id, {
        ...(fileId ? { file_id: fileId } : {}),
        share,
        remote_path: remotePath,
        ...currentCredBody(),
      });
      toast.info('File fetched via SMB');
      await loadFiles(h.id);
      if (fileId) await loadFileDetails(fileId);
    } catch (err) {
      toast.error(err.message || 'Failed to fetch file via SMB');
    } finally {
      setFetchingFileId(null);
    }
  }

  async function handleViewText(fileId, name) {
    setViewerName(name || 'File');
    setViewerExt(extensionOf(name));
    setViewerTruncated(false);
    setViewerLines([]);
    setViewerSearch('');
    setViewerCopied(false);
    setViewerLoading(true);
    setViewerOpen(true);
    try {
      const res = await filesApi.text(fileId);
      const raw = String(res?.text ?? '');
      setViewerLines(raw.split('\n'));
      setViewerTruncated(Boolean(res?.truncated));
    } catch (err) {
      toast.error(err.message || 'Failed to read text file');
      setViewerOpen(false);
    } finally {
      setViewerLoading(false);
    }
  }

  const viewerFilteredLines = createMemo(() => {
    const lines = viewerLines();
    const q = viewerSearch().trim().toLowerCase();
    const out = [];
    for (let i = 0; i < lines.length; i++) {
      if (!q || lines[i].toLowerCase().includes(q)) {
        out.push({ lineNo: i + 1, text: lines[i] });
      }
    }
    return out;
  });

  async function handleCopyViewer() {
    try {
      await copyText(viewerLines().join('\n'));
      setViewerCopied(true);
      toast.info('File content copied');
      setTimeout(() => setViewerCopied(false), 1800);
    } catch {
      toast.error('Failed to copy content');
    }
  }

  async function handleDownloadFile(fileId, name) {
    try {
      await filesApi.download(fileId, name);
    } catch (err) {
      toast.error(err.message || 'Failed to download file');
    }
  }

  // Trigger quick file upload to a specific share & remote_dir.
  function triggerQuickUpload(share, remoteDir) {
    setPendingUploadTarget({ share, remoteDir: remoteDir || '' });
    if (hiddenFileInput) {
      hiddenFileInput.value = '';
      hiddenFileInput.click();
    }
  }

  async function performUpload(file, share, remoteDir) {
    const h = host();
    if (!h || !file || !share) return;
    setUploading(true);
    try {
      // Raw bytes + X-Smb-* headers ONLY (never query string).
      await filesApi.upload(h.id, file, {
        share,
        remote_dir: remoteDir || '',
        filename: file.name,
        ...currentCredBody(),
      });
      toast.info(`Uploaded ${file.name} to //${share}`);
      await loadFiles(h.id);
    } catch (err) {
      toast.error(err.message || 'Failed to upload file');
    } finally {
      setUploading(false);
    }
  }

  async function onHiddenFilePicked(e) {
    const file = e.currentTarget.files?.[0];
    const target = pendingUploadTarget();
    setPendingUploadTarget(null);
    if (!file || !target) return;
    await performUpload(file, target.share, target.remoteDir);
  }

  function openUploadModal() {
    const defShare =
      selectedShare() ||
      selectedRow()?.share ||
      shares()[0]?.name ||
      '';
    const defDir = selectedRow()?.dir ? selectedRow().remoteDir : '';
    setUploadShare(defShare);
    setUploadRemoteDir(defDir);
    setUploadPickedFile(null);
    setUploadModalOpen(true);
  }

  async function handleUploadModalSubmit(e) {
    if (e) e.preventDefault();
    const file = uploadPickedFile();
    const share = uploadShare().trim();
    if (!share) {
      toast.error('Select or enter a share name');
      return;
    }
    if (!file) {
      toast.error('Choose a file to upload');
      return;
    }
    setUploadModalOpen(false);
    await performUpload(file, share, uploadRemoteDir().trim());
  }

  // Cleanup on unmount.
  onCleanup(() => {
    loadSeq++;
    treeSeq++;
    detailsSeq++;
  });

  const activeFileView = createMemo(() => {
    const row = selectedRow();
    if (!row) return null;
    const det = selectedDetails();
    const isFile = row.isFile;
    const name = det?.name || row.node?.name || '';
    const ext = extensionOf(name);
    const localPath = det?.local_path || row.node?.local_path || '';
    const hasLocal = Boolean(localPath);
    const canViewText = isFile && hasLocal && TEXT_EXTENSIONS.has(ext);
    return {
      row,
      det,
      isFile,
      name,
      ext,
      fileId: det?.id ?? row.node?.id ?? null,
      share: det?.share_name ?? row.share,
      remoteDir: row.dir ? row.remoteDir : String(det?.path || '').replace(/^\/+|\/+$/g, ''),
      fullPath: det?.full_path || `//${row.share}/${row.remoteDir}`.replace(/\/+/g, '/'),
      size: det?.size ?? row.node?.size ?? null,
      lastModified: det?.last_modified || row.node?.last_modified || '',
      interesting: Boolean(det?.is_interesting ?? row.node?.is_interesting),
      interestReason: det?.interest_reason || row.node?.interest_reason || '',
      readable: Boolean(det?.is_readable ?? row.readable),
      writable: Boolean(det?.is_writable ?? row.writable),
      localPath,
      hasLocal,
      canViewText,
      contentPreview: det?.content_preview || '',
    };
  });

  return (
    <div class="flex h-full min-h-0 flex-col gap-3">
      {/* Hidden input for direct tree/details upload */}
      <input
        ref={(el) => {
          hiddenFileInput = el;
        }}
        type="file"
        class="hidden"
        onChange={onHiddenFilePicked}
      />

      <Show
        when={!loading() || host()}
        fallback={
          <div
            class="card flex h-48 items-center justify-center gap-2 text-sm"
            style={{ color: 'var(--text-muted)' }}
          >
            <Loader2 class="h-4 w-4 animate-spin" />
            Loading host…
          </div>
        }
      >
        <Show
          when={host()}
          fallback={
            <div class="card flex flex-col items-center justify-center gap-3 p-8 text-center">
              <p class="text-sm font-medium" style={{ color: 'var(--danger)' }}>
                {loadError() || 'Host not found.'}
              </p>
              <button type="button" class="btn btn-sm" onClick={() => navigate('/')}>
                <ArrowLeft class="h-3.5 w-3.5" />
                Back to Dashboard
              </button>
            </div>
          }
        >
          {(h) => (
            <>
              {/* Header */}
              <div class="card flex flex-col gap-3 px-4 py-3">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      class="btn btn-sm"
                      onClick={() => navigate(`/project/${h().project_id}`, { openTab: 'assets' })}
                    >
                      <ArrowLeft class="h-3.5 w-3.5" />
                      Back to Project
                    </button>
                    <h1 class="text-base font-semibold" style={{ color: 'var(--text)' }}>
                      {displayNameOf(h())}
                    </h1>
                    <Show when={h().ip_address}>
                      <span
                        class="rounded border px-1.5 py-0.5 font-mono text-xs tabular-nums"
                        style={{
                          'border-color': 'var(--border)',
                          'background-color': 'var(--surface-2)',
                        }}
                      >
                        {h().ip_address}
                      </span>
                    </Show>
                    <Show when={h().fqdn}>
                      <span class="font-mono text-xs" style={{ color: 'var(--text-muted)' }}>
                        {h().fqdn}
                      </span>
                    </Show>
                    <Show when={h().os_info}>
                      <span class="text-xs" style={{ color: 'var(--text-muted)' }}>
                        {h().os_info}
                      </span>
                    </Show>
                    <span
                      class={`rounded border px-1.5 py-0.5 text-[11px] leading-none font-medium ${
                        h().status === 'up'
                          ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                          : 'border-amber-500/40 bg-amber-500/15 text-amber-700 dark:text-amber-300'
                      }`}
                    >
                      {h().status || 'unknown'}
                    </span>
                    <Show when={smbSigningOf(h()) !== null}>
                      <span
                        class={`rounded border px-1.5 py-0.5 text-[11px] leading-none font-medium ${
                          smbSigningOf(h())
                            ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                            : 'border-red-500/40 bg-red-500/15 text-red-700 dark:text-red-300'
                        }`}
                      >
                        SMB Signing: {smbSigningOf(h()) ? 'Enabled' : 'Disabled'}
                      </span>
                    </Show>
                    <Show when={h().excluded}>
                      <span class="rounded border border-red-500/40 bg-red-500/15 px-1.5 py-0.5 text-[11px] leading-none font-medium text-red-700 dark:text-red-300">
                        Excluded from scope
                      </span>
                    </Show>
                  </div>

                  <div class="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      class="btn btn-sm"
                      disabled={Boolean(scanDisabledReason())}
                      title={scanDisabledReason() || 'Run Host Script Scan'}
                      onClick={openScriptScanModal}
                    >
                      <Play class="h-3.5 w-3.5" />
                      Script Scan
                    </button>
                    <button
                      type="button"
                      class={`btn btn-sm ${
                        h().excluded
                          ? 'border-emerald-500/40 text-emerald-700 dark:text-emerald-300'
                          : 'border-red-500/40 text-red-700 dark:text-red-300'
                      }`}
                      disabled={busyScope()}
                      onClick={handleToggleExcluded}
                    >
                      <Show
                        when={h().excluded}
                        fallback={
                          <>
                            <Ban class="h-3.5 w-3.5" />
                            Exclude
                          </>
                        }
                      >
                        <CheckCircle2 class="h-3.5 w-3.5" />
                        Include
                      </Show>
                    </button>
                    <button
                      type="button"
                      class="btn btn-sm hover:border-red-500/60 hover:text-red-600 dark:hover:text-red-400"
                      onClick={() => setConfirmDelete(true)}
                    >
                      <Trash2 class="h-3.5 w-3.5" />
                      Delete
                    </button>
                  </div>
                </div>

                {/* Details + Editable Notes & Tags */}
                <div
                  class="grid grid-cols-1 gap-3 border-t pt-3 lg:grid-cols-3"
                  style={{ 'border-color': 'var(--border)' }}
                >
                  {/* Metadata summary */}
                  <div class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
                    <span style={{ color: 'var(--text-muted)' }}>Hostname</span>
                    <span class="truncate">{h().hostname || '—'}</span>
                    <span style={{ color: 'var(--text-muted)' }}>Domain</span>
                    <span class="truncate">{domainOf(h()) || '—'}</span>
                    <span style={{ color: 'var(--text-muted)' }}>Discovered</span>
                    <span class="truncate font-mono text-[11px] tabular-nums">
                      {h().discovered_at || '—'}
                    </span>
                    <span style={{ color: 'var(--text-muted)' }}>Counts</span>
                    <span class="tabular-nums">
                      {h().service_count ?? h().services?.length ?? 0} services ·{' '}
                      {h().execution_count ?? executions().length} runs · {h().file_count ?? 0} files
                    </span>
                  </div>

                  {/* Tags editor */}
                  <div class="flex flex-col gap-1.5">
                    <span class="text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                      Tags
                    </span>
                    <div class="flex flex-wrap items-center gap-1">
                      <For each={tagsEdit()}>
                        {(tag) => (
                          <span class="inline-flex items-center gap-1 rounded border border-blue-500/40 bg-blue-500/15 px-1.5 py-0.5 text-[11px] font-medium text-blue-700 dark:text-blue-300">
                            {tag}
                            <button
                              type="button"
                              class="hover:text-red-500"
                              aria-label={`Remove tag ${tag}`}
                              onClick={() => removeTagChip(tag)}
                            >
                              <X class="h-3 w-3" />
                            </button>
                          </span>
                        )}
                      </For>
                      <input
                        type="text"
                        class="input w-36 py-0.5 text-xs"
                        placeholder="Add tag + Enter"
                        value={tagDraft()}
                        onInput={(e) => setTagDraft(e.currentTarget.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ',') {
                            e.preventDefault();
                            addTagChip(tagDraft());
                          }
                        }}
                      />
                    </div>
                  </div>

                  {/* Notes editor */}
                  <div class="flex flex-col gap-1.5">
                    <div class="flex items-center justify-between">
                      <span class="text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                        Notes
                      </span>
                      <div class="flex items-center gap-1">
                        <Show when={metaDirty()}>
                          <button
                            type="button"
                            class="btn btn-sm btn-ghost px-1.5 py-0.5 text-[11px]"
                            onClick={handleResetMeta}
                          >
                            Reset
                          </button>
                        </Show>
                        <button
                          type="button"
                          class={`btn btn-sm px-2 py-0.5 text-[11px] ${
                            metaDirty() || tagDraft().trim() ? 'btn-primary' : ''
                          }`}
                          disabled={(!metaDirty() && !tagDraft().trim()) || savingMeta()}
                          onClick={handleSaveMeta}
                        >
                          <Save class="h-3 w-3" />
                          {savingMeta() ? 'Saving…' : 'Save'}
                        </button>
                      </div>
                    </div>
                    <textarea
                      class="input min-h-[52px] resize-y text-xs"
                      placeholder="Host notes…"
                      value={notesEdit()}
                      onInput={(e) => setNotesEdit(e.currentTarget.value)}
                    />
                  </div>
                </div>
              </div>

              {/* Sub-tabs */}
              <div
                class="flex shrink-0 items-center gap-1 border-b"
                style={{ 'border-color': 'var(--border)' }}
              >
                <For
                  each={[
                    { id: 'services', label: `Services (${h().services?.length || 0})`, icon: Server },
                    { id: 'executions', label: `Executions (${executions().length})`, icon: Terminal },
                    { id: 'timeline', label: `Timeline (${timeline().length})`, icon: Clock },
                    { id: 'files', label: `Files (SMB)`, icon: HardDrive },
                  ]}
                >
                  {(tab) => {
                    const Icon = tab.icon;
                    const active = () => activeTab() === tab.id;
                    return (
                      <button
                        type="button"
                        class={`inline-flex items-center gap-1.5 border-b-2 px-3 py-2 text-xs font-medium transition-colors ${
                          active()
                            ? 'border-[var(--accent)] text-[var(--accent)]'
                            : 'border-transparent hover:text-[var(--text)]'
                        }`}
                        style={{ color: active() ? 'var(--accent)' : 'var(--text-muted)' }}
                        onClick={() => setActiveTab(tab.id)}
                      >
                        <Icon class="h-3.5 w-3.5" />
                        {tab.label}
                      </button>
                    );
                  }}
                </For>
              </div>

              {/* Tab Content */}
              <div class="min-h-0 flex-1 overflow-y-auto">
                {/* 1. Services Tab */}
                <Show when={activeTab() === 'services'}>
                  <div class="flex flex-col gap-2.5">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <span class="text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
                        Discovered and manually added services
                      </span>
                      <div class="flex items-center gap-1.5">
                        <button type="button" class="btn btn-sm" onClick={openAddService}>
                          <Plus class="h-3.5 w-3.5" />
                          Add Service
                        </button>
                        <button
                          type="button"
                          class="btn btn-sm btn-primary"
                          disabled={Boolean(scanDisabledReason())}
                          title={scanDisabledReason() || 'Run NSE script scan against selected services'}
                          onClick={openScriptScanModal}
                        >
                          <Play class="h-3.5 w-3.5" />
                          Run Host Script Scan
                        </button>
                      </div>
                    </div>

                    <Show
                      when={h().services && h().services.length > 0}
                      fallback={
                        <div class="card flex h-36 flex-col items-center justify-center gap-2 text-center">
                          <p class="text-sm font-medium">No services discovered</p>
                          <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                            Run a port scan or add a service manually.
                          </p>
                        </div>
                      }
                    >
                      <div class="card overflow-x-auto">
                        <table class="w-full border-collapse text-left text-xs">
                          <thead>
                            <tr
                              class="border-b text-[11px] font-semibold uppercase tracking-wide"
                              style={{
                                'border-color': 'var(--border)',
                                'background-color': 'var(--surface-2)',
                                color: 'var(--text-muted)',
                              }}
                            >
                              <th class="px-3 py-2">Port / Proto</th>
                              <th class="px-3 py-2">Service</th>
                              <th class="px-3 py-2">Product / Version</th>
                              <th class="px-3 py-2">State</th>
                              <th class="px-3 py-2">SSL</th>
                              <th class="px-3 py-2">NSE Scripts / Banner</th>
                            </tr>
                          </thead>
                          <tbody>
                            <For each={h().services}>
                              {(svc) => {
                                const scripts = () => parseNseScripts(svc);
                                const isExpanded = () => expandedScripts().has(svc.id);
                                return (
                                  <>
                                    <tr
                                      class="border-b hover:bg-[var(--surface-2)]"
                                      style={{ 'border-color': 'var(--border)' }}
                                    >
                                      <td class="px-3 py-2 font-mono font-semibold text-[var(--accent)] tabular-nums whitespace-nowrap">
                                        {svc.port}/{svc.protocol || 'tcp'}
                                      </td>
                                      <td class="px-3 py-2 font-medium">
                                        {svc.name || 'unknown'}
                                      </td>
                                      <td class="px-3 py-2" style={{ color: 'var(--text-muted)' }}>
                                        {[svc.product, svc.version].filter(Boolean).join(' ') || '—'}
                                      </td>
                                      <td class="px-3 py-2">
                                        <span
                                          class={`inline-flex rounded border px-1.5 py-0 text-[10px] leading-4 font-medium ${
                                            svc.state === 'open'
                                              ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                                              : 'border-zinc-500/40 bg-zinc-500/15 text-zinc-600 dark:text-zinc-300'
                                          }`}
                                        >
                                          {svc.state || 'unknown'}
                                        </span>
                                      </td>
                                      <td class="px-3 py-2">
                                        <Show when={svc.ssl} fallback={<span class="opacity-45">—</span>}>
                                          <span class="inline-flex items-center gap-0.5 rounded border border-purple-500/40 bg-purple-500/15 px-1.5 py-0 text-[10px] leading-4 font-medium text-purple-700 dark:text-purple-300">
                                            <Shield class="h-2.5 w-2.5" />
                                            SSL
                                          </span>
                                        </Show>
                                      </td>
                                      <td class="px-3 py-2">
                                        <Show
                                          when={scripts().length > 0 || svc.banner}
                                          fallback={<span class="opacity-45">—</span>}
                                        >
                                          <button
                                            type="button"
                                            class="inline-flex items-center gap-1 text-[11px] text-[var(--accent)] hover:underline"
                                            onClick={() => toggleScriptRow(svc.id)}
                                          >
                                            {isExpanded() ? (
                                              <ChevronDown class="h-3 w-3" />
                                            ) : (
                                              <ChevronRight class="h-3 w-3" />
                                            )}
                                            {scripts().length > 0
                                              ? `${scripts().length} script${scripts().length === 1 ? '' : 's'}`
                                              : 'View banner'}
                                          </button>
                                        </Show>
                                      </td>
                                    </tr>
                                    <Show when={isExpanded()}>
                                      <tr
                                        class="border-b"
                                        style={{
                                          'border-color': 'var(--border)',
                                          'background-color': 'var(--surface-2)',
                                        }}
                                      >
                                        <td colspan="6" class="px-4 py-2.5">
                                          <div class="flex flex-col gap-2">
                                            <Show when={svc.banner}>
                                              <div>
                                                <div
                                                  class="mb-0.5 text-[10px] font-semibold uppercase"
                                                  style={{ color: 'var(--text-muted)' }}
                                                >
                                                  Banner
                                                </div>
                                                <pre
                                                  class="overflow-x-auto rounded border p-2 font-mono text-[11px]"
                                                  style={{
                                                    'background-color': 'var(--surface)',
                                                    'border-color': 'var(--border)',
                                                  }}
                                                >
                                                  {svc.banner}
                                                </pre>
                                              </div>
                                            </Show>
                                            <For each={scripts()}>
                                              {(sc) => (
                                                <div>
                                                  <div class="mb-0.5 font-mono text-[11px] font-semibold text-[var(--accent)]">
                                                    {sc.name}
                                                  </div>
                                                  <pre
                                                    class="overflow-x-auto rounded border p-2 font-mono text-[11px]"
                                                    style={{
                                                      'background-color': 'var(--surface)',
                                                      'border-color': 'var(--border)',
                                                    }}
                                                  >
                                                    {sc.output}
                                                  </pre>
                                                </div>
                                              )}
                                            </For>
                                          </div>
                                        </td>
                                      </tr>
                                    </Show>
                                  </>
                                );
                              }}
                            </For>
                          </tbody>
                        </table>
                      </div>
                    </Show>
                  </div>
                </Show>

                {/* 2. Executions Tab */}
                <Show when={activeTab() === 'executions'}>
                  <Show
                    when={executions().length > 0}
                    fallback={
                      <div class="card flex h-36 flex-col items-center justify-center gap-1 text-center">
                        <p class="text-sm font-medium">No executions yet</p>
                        <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                          Run a checklist item or script scan against this host.
                        </p>
                      </div>
                    }
                  >
                    <div class="card overflow-x-auto">
                      <table class="w-full border-collapse text-left text-xs">
                        <thead>
                          <tr
                            class="border-b text-[11px] font-semibold uppercase tracking-wide"
                            style={{
                              'border-color': 'var(--border)',
                              'background-color': 'var(--surface-2)',
                              color: 'var(--text-muted)',
                            }}
                          >
                            <th class="px-3 py-2">ID</th>
                            <th class="px-3 py-2">Status</th>
                            <th class="px-3 py-2">Item / Command</th>
                            <th class="px-3 py-2">Ver</th>
                            <th class="px-3 py-2">Exit</th>
                            <th class="px-3 py-2">Started</th>
                            <th class="px-3 py-2">Completed</th>
                          </tr>
                        </thead>
                        <tbody>
                          <For each={executions()}>
                            {(ex) => (
                              <tr
                                class="cursor-pointer border-b hover:bg-[var(--surface-2)]"
                                style={{ 'border-color': 'var(--border)' }}
                                onClick={() => setModalExecId(ex.id)}
                              >
                                <td class="px-3 py-2 font-mono tabular-nums text-[var(--accent)]">
                                  #{ex.id}
                                </td>
                                <td class="px-3 py-2">
                                  <StatusBadge status={ex.status} size="xs" />
                                </td>
                                <td class="max-w-md px-3 py-2">
                                  <div class="truncate font-medium">
                                    {ex.item_name || `Item #${ex.item_id}`}
                                  </div>
                                  <div
                                    class="truncate font-mono text-[11px]"
                                    style={{ color: 'var(--text-muted)' }}
                                    title={ex.command}
                                  >
                                    {ex.command}
                                  </div>
                                </td>
                                <td class="px-3 py-2 tabular-nums">v{ex.version}</td>
                                <td class="px-3 py-2 font-mono tabular-nums">
                                  {ex.exit_code ?? '—'}
                                </td>
                                <td
                                  class="px-3 py-2 font-mono text-[11px] tabular-nums whitespace-nowrap"
                                  style={{ color: 'var(--text-muted)' }}
                                >
                                  {ex.started_at || 'Pending'}
                                </td>
                                <td
                                  class="px-3 py-2 font-mono text-[11px] tabular-nums whitespace-nowrap"
                                  style={{ color: 'var(--text-muted)' }}
                                >
                                  {ex.completed_at || '—'}
                                </td>
                              </tr>
                            )}
                          </For>
                        </tbody>
                      </table>
                    </div>
                  </Show>
                </Show>

                {/* 3. Timeline Tab */}
                <Show when={activeTab() === 'timeline'}>
                  <Show
                    when={timeline().length > 0}
                    fallback={
                      <div class="card flex h-36 flex-col items-center justify-center gap-1 text-center">
                        <p class="text-sm font-medium">No timeline events yet</p>
                        <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
                          Executions on this host will appear here in chronological order.
                        </p>
                      </div>
                    }
                  >
                    <div class="card divide-y" style={{ 'border-color': 'var(--border)' }}>
                      <For each={timeline()}>
                        {(entry, idx) => {
                          const execNum = () => timeline().length - idx();
                          return (
                            <button
                              type="button"
                              class="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left text-xs transition-colors hover:bg-[var(--surface-2)]"
                              onClick={() => setModalExecId(entry.id)}
                            >
                              <div class="flex min-w-0 items-center gap-3">
                                <span
                                  class={`h-2.5 w-2.5 shrink-0 rounded-full ${statusDotClass(
                                    entry.status
                                  )}`}
                                />
                                <div class="min-w-0">
                                  <div class="flex items-center gap-2">
                                    <span class="font-semibold">Execution #{execNum()}</span>
                                    <span
                                      class="font-mono text-[11px] tabular-nums"
                                      style={{ color: 'var(--text-muted)' }}
                                    >
                                      (id #{entry.id} · v{entry.version})
                                    </span>
                                    <StatusBadge status={entry.status} size="xs" />
                                  </div>
                                  <div
                                    class="font-mono text-[11px] tabular-nums"
                                    style={{ color: 'var(--text-muted)' }}
                                  >
                                    Started: {entry.started_at || 'Pending'}
                                    <Show when={entry.completed_at}>
                                      {` · Completed: ${entry.completed_at}`}
                                    </Show>
                                  </div>
                                </div>
                              </div>
                              <span class="shrink-0 text-[11px] text-[var(--accent)]">
                                View output →
                              </span>
                            </button>
                          );
                        }}
                      </For>
                    </div>
                  </Show>
                </Show>

                {/* 4. Files (SMB) Tab */}
                <Show when={activeTab() === 'files'}>
                  <div class="flex flex-col gap-3 pb-4">
                    {/* SMB Credentials Bar */}
                    <div class="card flex flex-col gap-2 px-3 py-2.5">
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex items-center gap-2 text-xs">
                          <KeyRound class="h-3.5 w-3.5 text-[var(--accent)]" />
                          <span class="font-semibold">SMB Credentials</span>
                          <Show when={credSource() === 'auto'}>
                            <span class="rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0 text-[10px] leading-4 text-emerald-700 dark:text-emerald-300">
                              Auto ({credDomainName() || 'AD domain'})
                            </span>
                          </Show>
                          <Show when={credSource() === 'project'}>
                            <span class="rounded border border-blue-500/40 bg-blue-500/15 px-1.5 py-0 text-[10px] leading-4 text-blue-700 dark:text-blue-300">
                              Project credentials
                            </span>
                          </Show>
                          <Show when={credSource() === 'none'}>
                            <span class="rounded border border-amber-500/40 bg-amber-500/15 px-1.5 py-0 text-[10px] leading-4 text-amber-700 dark:text-amber-300">
                              None configured
                            </span>
                          </Show>
                        </div>
                        <button
                          type="button"
                          class="btn btn-sm"
                          disabled={savingCreds()}
                          onClick={handleSaveSmbCreds}
                        >
                          <Save class="h-3.5 w-3.5" />
                          {savingCreds() ? 'Saving…' : 'Save to Project'}
                        </button>
                      </div>

                      <div class="grid grid-cols-1 gap-2 sm:grid-cols-3">
                        <input
                          type="text"
                          class="input py-1 text-xs"
                          placeholder="Domain (optional)"
                          value={credDomain()}
                          onInput={(e) => setCredDomain(e.currentTarget.value)}
                        />
                        <input
                          type="text"
                          class="input py-1 text-xs"
                          placeholder="Username"
                          value={credUser()}
                          onInput={(e) => setCredUser(e.currentTarget.value)}
                        />
                        <div class="relative flex items-center">
                          <input
                            type={showPass() ? 'text' : 'password'}
                            class="input py-1 pr-8 text-xs"
                            placeholder="Password"
                            value={credPass()}
                            onInput={(e) => setCredPass(e.currentTarget.value)}
                          />
                          <button
                            type="button"
                            class="absolute right-1.5 p-0.5"
                            title={showPass() ? 'Hide password' : 'Show password'}
                            onClick={() => setShowPass((v) => !v)}
                          >
                            {showPass() ? (
                              <EyeOff class="h-3.5 w-3.5" style={{ color: 'var(--text-muted)' }} />
                            ) : (
                              <Eye class="h-3.5 w-3.5" style={{ color: 'var(--text-muted)' }} />
                            )}
                          </button>
                        </div>
                      </div>
                    </div>

                    {/* Discovered Shares */}
                    <div class="flex flex-col gap-2">
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex items-center gap-2">
                          <h3 class="text-xs font-semibold">
                            Discovered Shares ({shares().length})
                          </h3>
                          <Show when={uploading()}>
                            <span class="inline-flex items-center gap-1 text-xs text-[var(--accent)]">
                              <Loader2 class="h-3 w-3 animate-spin" />
                              Uploading…
                            </span>
                          </Show>
                        </div>
                        <div class="flex items-center gap-1.5">
                          <button
                            type="button"
                            class="btn btn-sm"
                            disabled={uploading()}
                            onClick={openUploadModal}
                          >
                            <Upload class="h-3.5 w-3.5" />
                            Upload File
                          </button>
                          <button
                            type="button"
                            class="btn btn-sm"
                            disabled={treeLoading()}
                            onClick={() => loadFiles(h().id, true)}
                          >
                            <RefreshCw
                              class={`h-3.5 w-3.5 ${treeLoading() ? 'animate-spin' : ''}`}
                            />
                            Refresh
                          </button>
                        </div>
                      </div>

                      <Show
                        when={shares().length > 0}
                        fallback={
                          <div
                            class="card px-3 py-3 text-xs"
                            style={{ color: 'var(--text-muted)' }}
                          >
                            No shares discovered yet — run smbmap, netexec, or showmount to discover
                            shares.
                          </div>
                        }
                      >
                        <div class="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-3">
                          <For each={shares()}>
                            {(sh) => {
                              const active = () => selectedShare() === sh.name;
                              return (
                                <button
                                  type="button"
                                  class={`card flex flex-col gap-1 px-3 py-2 text-left text-xs transition-colors ${
                                    active()
                                      ? 'border-[var(--accent)] ring-1 ring-[var(--accent)]'
                                      : 'hover:border-[var(--accent)]'
                                  }`}
                                  onClick={() =>
                                    setSelectedShare((prev) => (prev === sh.name ? '' : sh.name))
                                  }
                                >
                                  <div class="flex items-center justify-between gap-2">
                                    <span class="truncate font-semibold">{sh.name}</span>
                                    <span class="rounded border border-blue-500/40 bg-blue-500/15 px-1.5 py-0 text-[10px] leading-4 font-medium text-blue-700 dark:text-blue-300">
                                      {sh.kind}
                                    </span>
                                  </div>
                                  <div class="flex flex-wrap items-center gap-2 text-[11px]">
                                    <span
                                      class={
                                        sh.readable
                                          ? 'text-emerald-600 dark:text-emerald-400'
                                          : 'opacity-50'
                                      }
                                    >
                                      {sh.readable ? 'Read' : 'No Read'}
                                    </span>
                                    <span
                                      class={
                                        sh.writable
                                          ? 'text-amber-600 dark:text-amber-400'
                                          : 'opacity-50'
                                      }
                                    >
                                      {sh.writable ? 'Write' : 'No Write'}
                                    </span>
                                    <Show when={sh.fileCount > 0}>
                                      <span
                                        class="tabular-nums"
                                        style={{ color: 'var(--text-muted)' }}
                                      >
                                        {sh.fileCount} files
                                      </span>
                                    </Show>
                                  </div>
                                  <Show when={sh.comment}>
                                    <div
                                      class="truncate text-[11px]"
                                      style={{ color: 'var(--text-muted)' }}
                                    >
                                      {sh.comment}
                                    </div>
                                  </Show>
                                </button>
                              );
                            }}
                          </For>
                        </div>
                      </Show>
                    </div>

                    {/* Tree + Selected File Details */}
                    <div class="grid grid-cols-1 gap-3 lg:grid-cols-[1fr_340px]">
                      {/* Interactive Directory Tree */}
                      <div class="card flex min-h-[340px] flex-col overflow-hidden">
                        <div
                          class="flex flex-wrap items-center justify-between gap-2 border-b px-3 py-2"
                          style={{
                            'border-color': 'var(--border)',
                            'background-color': 'var(--surface-2)',
                          }}
                        >
                          <div class="flex items-center gap-2 text-xs font-semibold">
                            <span>
                              {selectedShare()
                                ? `Files in ${selectedShare()}`
                                : 'All Discovered Files'}
                            </span>
                            <Show when={selectedShare()}>
                              <button
                                type="button"
                                class="text-[11px] font-medium text-[var(--accent)] hover:underline"
                                onClick={() => setSelectedShare('')}
                              >
                                Show All
                              </button>
                            </Show>
                          </div>
                          <div class="relative flex items-center">
                            <Search
                              class="pointer-events-none absolute left-2 h-3 w-3"
                              style={{ color: 'var(--text-muted)' }}
                            />
                            <input
                              type="text"
                              class="input w-48 py-0.5 pl-6 pr-2 text-xs"
                              placeholder="Search files..."
                              value={fileSearch()}
                              onInput={(e) => setFileSearch(e.currentTarget.value)}
                            />
                          </div>
                        </div>

                        <Show
                          when={flatTreeRows().length > 0}
                          fallback={
                            <div
                              class="flex flex-1 flex-col items-center justify-center gap-1 p-6 text-center text-xs"
                              style={{ color: 'var(--text-muted)' }}
                            >
                              <Show
                                when={Object.keys(tree()).length > 0}
                                fallback={
                                  <>
                                    <p class="font-medium" style={{ color: 'var(--text)' }}>
                                      No files discovered yet
                                    </p>
                                    <p>Run SMB/NFS enumeration to discover files.</p>
                                  </>
                                }
                              >
                                <p class="font-medium" style={{ color: 'var(--text)' }}>
                                  No files match the search
                                </p>
                              </Show>
                            </div>
                          }
                        >
                          <VirtualList
                            items={flatTreeRows()}
                            rowHeight={TREE_ROW_HEIGHT}
                            overscan={10}
                            class="h-[380px]"
                          >
                            {(row) => {
                              const isSelected = () => selectedRow()?.key === row.key;
                              const interesting = () => Boolean(row.node?.is_interesting);
                              const downloaded = () => Boolean(row.node?.local_path);
                              const sizeStr = () => formatSize(row.node?.size);
                              return (
                                <div
                                  class={`flex h-full cursor-pointer items-center justify-between gap-2 px-2 text-xs transition-colors ${
                                    isSelected()
                                      ? 'bg-blue-500/15'
                                      : interesting()
                                        ? 'bg-amber-500/10 hover:bg-amber-500/15'
                                        : 'hover:bg-[var(--surface-2)]'
                                  }`}
                                  style={{ 'padding-left': `${row.depth * 16 + 8}px` }}
                                  onClick={() => handleSelectTreeRow(row)}
                                >
                                  <div class="flex min-w-0 items-center gap-1.5">
                                    <Show
                                      when={row.hasKids}
                                      fallback={<span class="w-4 shrink-0" />}
                                    >
                                      <button
                                        type="button"
                                        class="flex h-4 w-4 shrink-0 items-center justify-center rounded hover:bg-black/10 dark:hover:bg-white/10"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          toggleTreeNode(row.key);
                                        }}
                                      >
                                        {row.expanded ? (
                                          <ChevronDown class="h-3 w-3" />
                                        ) : (
                                          <ChevronRight class="h-3 w-3" />
                                        )}
                                      </button>
                                    </Show>

                                    <Show
                                      when={row.dir}
                                      fallback={
                                        <File
                                          class={`h-3.5 w-3.5 shrink-0 ${
                                            interesting()
                                              ? 'text-amber-500'
                                              : 'opacity-65'
                                          }`}
                                        />
                                      }
                                    >
                                      <Show
                                        when={row.expanded}
                                        fallback={
                                          <Folder
                                            class={`h-3.5 w-3.5 shrink-0 ${
                                              row.node?.type === 'share'
                                                ? 'text-blue-500'
                                                : 'text-amber-500'
                                            }`}
                                          />
                                        }
                                      >
                                        <FolderOpen
                                          class={`h-3.5 w-3.5 shrink-0 ${
                                            row.node?.type === 'share'
                                              ? 'text-blue-500'
                                              : 'text-amber-500'
                                          }`}
                                        />
                                      </Show>
                                    </Show>

                                    <span
                                      class={`truncate ${
                                        interesting()
                                          ? 'font-semibold text-amber-600 dark:text-amber-300'
                                          : ''
                                      }`}
                                      title={row.node?.name}
                                    >
                                      {row.node?.name}
                                    </span>

                                    <Show when={interesting()}>
                                      <span class="shrink-0 inline-flex items-center gap-0.5 rounded border border-amber-500/40 bg-amber-500/15 px-1 py-0 text-[10px] leading-4 text-amber-700 dark:text-amber-300">
                                        <Sparkles class="h-2.5 w-2.5" />
                                        {row.node?.interest_reason || 'interesting'}
                                      </span>
                                    </Show>
                                    <Show when={row.dir && row.node?.type === 'share' && row.readable}>
                                      <span class="shrink-0 rounded border border-emerald-500/40 bg-emerald-500/15 px-1 py-0 text-[10px] leading-4 text-emerald-700 dark:text-emerald-300">
                                        R
                                      </span>
                                    </Show>
                                    <Show when={row.dir && row.writable}>
                                      <span class="shrink-0 rounded border border-amber-500/40 bg-amber-500/15 px-1 py-0 text-[10px] leading-4 text-amber-700 dark:text-amber-300">
                                        W
                                      </span>
                                    </Show>
                                    <Show when={downloaded()}>
                                      <span class="shrink-0 rounded border border-blue-500/40 bg-blue-500/15 px-1 py-0 text-[10px] leading-4 text-blue-700 dark:text-blue-300">
                                        downloaded
                                      </span>
                                    </Show>
                                  </div>

                                  <div class="flex shrink-0 items-center gap-1.5 pr-1">
                                    <Show when={sizeStr()}>
                                      <span
                                        class="text-[10px] tabular-nums"
                                        style={{ color: 'var(--text-muted)' }}
                                      >
                                        {sizeStr()}
                                      </span>
                                    </Show>
                                    <Show when={row.dir && row.writable}>
                                      <button
                                        type="button"
                                        class="btn btn-ghost btn-sm px-1.5 py-0 text-[10px] leading-4"
                                        title="Upload file to this directory"
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          triggerQuickUpload(row.share, row.remoteDir);
                                        }}
                                      >
                                        <Upload class="h-3 w-3" />
                                      </button>
                                    </Show>
                                  </div>
                                </div>
                              );
                            }}
                          </VirtualList>
                        </Show>
                      </div>

                      {/* Selected File / Folder Details Panel */}
                      <div class="card flex flex-col gap-3 p-3 text-xs">
                        <h4 class="font-semibold" style={{ color: 'var(--text)' }}>
                          Details & Actions
                        </h4>
                        <Show
                          when={activeFileView()}
                          fallback={
                            <p style={{ color: 'var(--text-muted)' }}>
                              Select a file or folder in the tree to inspect details, fetch via SMB,
                              view text, download, or upload files.
                            </p>
                          }
                        >
                          {(info) => (
                            <div class="flex flex-col gap-2.5">
                              <Show when={detailsLoading()}>
                                <div
                                  class="flex items-center gap-1.5 text-[11px]"
                                  style={{ color: 'var(--text-muted)' }}
                                >
                                  <Loader2 class="h-3 w-3 animate-spin" />
                                  Loading details…
                                </div>
                              </Show>

                              <div class="grid grid-cols-[auto_1fr] gap-x-2.5 gap-y-1">
                                <span style={{ color: 'var(--text-muted)' }}>Name</span>
                                <span class="break-all font-medium">{info().name}</span>
                                <span style={{ color: 'var(--text-muted)' }}>Share</span>
                                <span class="font-mono">{info().share}</span>
                                <span style={{ color: 'var(--text-muted)' }}>Path</span>
                                <span class="break-all font-mono text-[11px]">
                                  {info().fullPath}
                                </span>
                                <Show when={info().size}>
                                  <span style={{ color: 'var(--text-muted)' }}>Size</span>
                                  <span class="tabular-nums">{formatSize(info().size)}</span>
                                </Show>
                                <Show when={info().lastModified}>
                                  <span style={{ color: 'var(--text-muted)' }}>Modified</span>
                                  <span class="font-mono text-[11px]">{info().lastModified}</span>
                                </Show>
                                <span style={{ color: 'var(--text-muted)' }}>Access</span>
                                <div class="flex flex-wrap gap-1">
                                  <span
                                    class={`rounded border px-1 py-0 text-[10px] leading-4 ${
                                      info().readable
                                        ? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300'
                                        : 'border-zinc-500/30 opacity-60'
                                    }`}
                                  >
                                    {info().readable ? 'Readable' : 'Unverified Read'}
                                  </span>
                                  <span
                                    class={`rounded border px-1 py-0 text-[10px] leading-4 ${
                                      info().writable
                                        ? 'border-amber-500/40 bg-amber-500/15 text-amber-700 dark:text-amber-300'
                                        : 'border-zinc-500/30 opacity-60'
                                    }`}
                                  >
                                    {info().writable ? 'Writable' : 'Read-only'}
                                  </span>
                                  <Show when={info().hasLocal}>
                                    <span class="rounded border border-blue-500/40 bg-blue-500/15 px-1 py-0 text-[10px] leading-4 text-blue-700 dark:text-blue-300">
                                      Downloaded
                                    </span>
                                  </Show>
                                </div>
                              </div>

                              <Show when={info().interesting}>
                                <div class="rounded border border-amber-500/40 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-700 dark:text-amber-300">
                                  <strong>Interesting:</strong>{' '}
                                  {info().interestReason || 'Flagged during discovery'}
                                </div>
                              </Show>

                              <Show when={info().hasLocal}>
                                <div class="flex flex-col gap-0.5">
                                  <span
                                    class="text-[11px]"
                                    style={{ color: 'var(--text-muted)' }}
                                  >
                                    Local Copy
                                  </span>
                                  <div
                                    class="break-all rounded border px-2 py-1 font-mono text-[10px]"
                                    style={{
                                      'border-color': 'var(--border)',
                                      'background-color': 'var(--surface-2)',
                                    }}
                                  >
                                    {info().localPath}
                                  </div>
                                </div>
                              </Show>

                              <Show when={info().contentPreview}>
                                <div class="flex flex-col gap-0.5">
                                  <span
                                    class="text-[11px]"
                                    style={{ color: 'var(--text-muted)' }}
                                  >
                                    Preview
                                  </span>
                                  <pre
                                    class="max-h-32 overflow-auto rounded border p-2 font-mono text-[10px]"
                                    style={{
                                      'border-color': 'var(--border)',
                                      'background-color': 'var(--surface-2)',
                                    }}
                                  >
                                    {info().contentPreview}
                                  </pre>
                                </div>
                              </Show>

                              <div
                                class="flex flex-col gap-1.5 border-t pt-2.5"
                                style={{ 'border-color': 'var(--border)' }}
                              >
                                <Show when={info().isFile}>
                                  <button
                                    type="button"
                                    class="btn btn-primary btn-sm justify-start"
                                    disabled={fetchingFileId() !== null}
                                    onClick={() => handleFetchFile(info().row, info().det)}
                                  >
                                    <Show
                                      when={fetchingFileId() === (info().fileId ?? -1)}
                                      fallback={<Download class="h-3.5 w-3.5" />}
                                    >
                                      <Loader2 class="h-3.5 w-3.5 animate-spin" />
                                    </Show>
                                    {info().hasLocal ? 'Re-fetch via SMB' : 'Fetch via SMB'}
                                  </button>

                                  <Show when={info().canViewText}>
                                    <button
                                      type="button"
                                      class="btn btn-sm justify-start"
                                      onClick={() => handleViewText(info().fileId, info().name)}
                                    >
                                      <FileText class="h-3.5 w-3.5" />
                                      View Text
                                    </button>
                                  </Show>

                                  <Show when={info().hasLocal}>
                                    <button
                                      type="button"
                                      class="btn btn-sm justify-start"
                                      onClick={() => handleDownloadFile(info().fileId, info().name)}
                                    >
                                      <Download class="h-3.5 w-3.5" />
                                      Download
                                    </button>
                                  </Show>
                                </Show>

                                <button
                                  type="button"
                                  class="btn btn-sm justify-start"
                                  disabled={uploading()}
                                  onClick={() =>
                                    triggerQuickUpload(info().share, info().remoteDir)
                                  }
                                >
                                  <Upload class="h-3.5 w-3.5" />
                                  Upload File to {info().remoteDir ? `/${info().remoteDir}` : 'Share Root'}
                                </button>
                              </div>
                            </div>
                          )}
                        </Show>
                      </div>
                    </div>
                  </div>
                </Show>
              </div>
            </>
          )}
        </Show>
      </Show>

      {/* Execution Output Modal */}
      <Modal
        open={modalExecId() !== null}
        onClose={() => setModalExecId(null)}
        title={modalExecId() !== null ? `Execution #${modalExecId()}` : 'Execution'}
        width="xl"
      >
        <div class="h-[72vh] min-h-[360px]">
          <Show when={modalExecId() !== null}>
            <OutputViewer
              executionId={modalExecId()}
              onSelectExecution={(id) => setModalExecId(id)}
              onDeleted={() => {
                setModalExecId(null);
                const id = hostId();
                if (id) {
                  loadHostData(id, { silent: true });
                  loadTimeline(id);
                }
              }}
            />
          </Show>
        </div>
      </Modal>

      {/* Add Service Modal */}
      <Modal
        open={addSvcOpen()}
        onClose={() => !svcBusy() && setAddSvcOpen(false)}
        title="Add Service"
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={svcBusy()}
              onClick={() => setAddSvcOpen(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={svcBusy()}
              onClick={handleAddService}
            >
              {svcBusy() ? 'Adding…' : 'Add Service'}
            </button>
          </>
        }
      >
        <form class="flex flex-col gap-3 text-xs" onSubmit={handleAddService}>
          <Show when={svcError()}>
            <div class="rounded border border-red-500/40 bg-red-500/10 px-3 py-2 text-red-700 dark:text-red-300">
              {svcError()}
            </div>
          </Show>
          <div class="grid grid-cols-2 gap-3">
            <label class="flex flex-col gap-1">
              <span class="font-medium">Port *</span>
              <input
                type="number"
                min="0"
                max="65535"
                class="input font-mono"
                placeholder="445"
                autofocus
                value={svcPort()}
                onInput={(e) => setSvcPort(e.currentTarget.value)}
              />
            </label>
            <label class="flex flex-col gap-1">
              <span class="font-medium">Protocol</span>
              <select
                class="input"
                value={svcProto()}
                onChange={(e) => setSvcProto(e.currentTarget.value)}
              >
                <option value="tcp">tcp</option>
                <option value="udp">udp</option>
              </select>
            </label>
          </div>
          <div class="grid grid-cols-2 gap-3">
            <label class="flex flex-col gap-1">
              <span class="font-medium">Service Name</span>
              <input
                type="text"
                class="input"
                placeholder="microsoft-ds"
                value={svcName()}
                onInput={(e) => setSvcName(e.currentTarget.value)}
              />
            </label>
            <label class="flex flex-col gap-1">
              <span class="font-medium">State</span>
              <select
                class="input"
                value={svcState()}
                onChange={(e) => setSvcState(e.currentTarget.value)}
              >
                <option value="open">open</option>
                <option value="closed">closed</option>
                <option value="filtered">filtered</option>
              </select>
            </label>
          </div>
          <div class="grid grid-cols-2 gap-3">
            <label class="flex flex-col gap-1">
              <span class="font-medium">Product</span>
              <input
                type="text"
                class="input"
                placeholder="Samba"
                value={svcProduct()}
                onInput={(e) => setSvcProduct(e.currentTarget.value)}
              />
            </label>
            <label class="flex flex-col gap-1">
              <span class="font-medium">Version</span>
              <input
                type="text"
                class="input"
                placeholder="4.17"
                value={svcVersion()}
                onInput={(e) => setSvcVersion(e.currentTarget.value)}
              />
            </label>
          </div>
          <label class="inline-flex items-center gap-2">
            <input
              type="checkbox"
              checked={svcSsl()}
              onChange={(e) => setSvcSsl(e.currentTarget.checked)}
            />
            <span>SSL / TLS enabled</span>
          </label>
          <label class="flex flex-col gap-1">
            <span class="font-medium">Banner (optional)</span>
            <textarea
              class="input min-h-[60px] resize-y font-mono"
              placeholder="Service banner…"
              value={svcBanner()}
              onInput={(e) => setSvcBanner(e.currentTarget.value)}
            />
          </label>
          <button type="submit" class="hidden" aria-hidden="true" />
        </form>
      </Modal>

      {/* Run Host Script Scan Modal */}
      <Modal
        open={scanOpen()}
        onClose={() => !scanBusy() && setScanOpen(false)}
        title="Run Host Script Scan"
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={scanBusy()}
              onClick={() => setScanOpen(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={
                scanBusy() ||
                (openServiceNames().length > 0 && scanSelectedServices().length === 0)
              }
              onClick={handleRunScriptScan}
            >
              <Play class="h-3.5 w-3.5" />
              {scanBusy() ? 'Starting…' : 'Start Scan'}
            </button>
          </>
        }
      >
        <form class="flex flex-col gap-3 text-xs" onSubmit={handleRunScriptScan}>
          <Show when={scanError()}>
            <div class="rounded border border-red-500/40 bg-red-500/10 px-3 py-2 text-red-700 dark:text-red-300">
              {scanError()}
            </div>
          </Show>

          <div class="flex flex-col gap-1.5">
            <div class="flex items-center justify-between">
              <span class="font-medium">Services to Scan</span>
              <div class="flex items-center gap-2">
                <button
                  type="button"
                  class="text-[11px] text-[var(--accent)] hover:underline"
                  onClick={() => setScanSelectedServices([...openServiceNames()])}
                >
                  All
                </button>
                <button
                  type="button"
                  class="text-[11px] text-[var(--accent)] hover:underline"
                  onClick={() => setScanSelectedServices([])}
                >
                  None
                </button>
              </div>
            </div>
            <Show
              when={openServiceNames().length > 0}
              fallback={
                <p style={{ color: 'var(--text-muted)' }}>
                  No named open services found; default mapped services will be used.
                </p>
              }
            >
              <div
                class="flex max-h-40 flex-wrap gap-2 overflow-y-auto rounded border p-2"
                style={{
                  'border-color': 'var(--border)',
                  'background-color': 'var(--surface-2)',
                }}
              >
                <For each={openServiceNames()}>
                  {(name) => (
                    <label class="inline-flex cursor-pointer items-center gap-1.5 rounded border px-2 py-0.5 text-xs"
                      style={{
                        'border-color': 'var(--border)',
                        'background-color': 'var(--surface)',
                      }}
                    >
                      <input
                        type="checkbox"
                        checked={scanSelectedServices().includes(name)}
                        onChange={() => toggleScanService(name)}
                      />
                      <span class="font-mono">{name}</span>
                    </label>
                  )}
                </For>
              </div>
            </Show>
          </div>

          <label class="flex flex-col gap-1">
            <span class="font-medium">Nmap Timing Template (-T{scanTiming()})</span>
            <input
              type="range"
              min="0"
              max="5"
              step="1"
              value={scanTiming()}
              onInput={(e) => setScanTiming(Number(e.currentTarget.value))}
            />
            <div class="flex justify-between font-mono text-[10px]" style={{ color: 'var(--text-muted)' }}>
              <span>T0</span>
              <span>T1</span>
              <span>T2</span>
              <span>T3</span>
              <span>T4</span>
              <span>T5</span>
            </div>
          </label>

          <label class="flex flex-col gap-1">
            <span class="font-medium">Extra Args (optional)</span>
            <input
              type="text"
              class="input font-mono"
              placeholder="--script-args http.useragent=..."
              value={scanExtraArgs()}
              onInput={(e) => setScanExtraArgs(e.currentTarget.value)}
            />
          </label>
          <button type="submit" class="hidden" aria-hidden="true" />
        </form>
      </Modal>

      {/* Text File Viewer Modal */}
      <Modal
        open={viewerOpen()}
        onClose={() => setViewerOpen(false)}
        title={
          <span class="inline-flex flex-wrap items-center gap-2">
            <span>{viewerName()}</span>
            <Show when={viewerExt()}>
              <span class="rounded border px-1.5 py-0 text-[10px] leading-4 font-mono"
                style={{ 'border-color': 'var(--border)' }}
              >
                .{viewerExt()}
              </span>
            </Show>
            <Show when={viewerTruncated()}>
              <span class="rounded border border-amber-500/40 bg-amber-500/15 px-1.5 py-0 text-[10px] leading-4 text-amber-700 dark:text-amber-300">
                Truncated (1 MB limit)
              </span>
            </Show>
          </span>
        }
        width="xl"
      >
        <div class="flex h-[70vh] min-h-[300px] flex-col gap-2">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <div class="relative flex items-center">
                <Search
                  class="pointer-events-none absolute left-2 h-3.5 w-3.5"
                  style={{ color: 'var(--text-muted)' }}
                />
                <input
                  type="text"
                  class="input w-56 py-1 pl-7 text-xs"
                  placeholder="Filter lines..."
                  value={viewerSearch()}
                  onInput={(e) => setViewerSearch(e.currentTarget.value)}
                />
              </div>
              <span class="text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
                {viewerFilteredLines().length} / {viewerLines().length} lines
              </span>
            </div>
            <button type="button" class="btn btn-sm" onClick={handleCopyViewer}>
              {viewerCopied() ? (
                <>
                  <Check class="h-3.5 w-3.5 text-emerald-500" />
                  Copied
                </>
              ) : (
                <>
                  <Copy class="h-3.5 w-3.5" />
                  Copy
                </>
              )}
            </button>
          </div>

          <Show
            when={!viewerLoading()}
            fallback={
              <div
                class="flex flex-1 items-center justify-center gap-2 text-sm"
                style={{ color: 'var(--text-muted)' }}
              >
                <Loader2 class="h-4 w-4 animate-spin" />
                Loading file…
              </div>
            }
          >
            <div
              class="card min-h-0 flex-1 overflow-hidden font-mono text-xs"
              style={{ 'background-color': 'var(--bg)' }}
            >
              <VirtualList
                items={viewerFilteredLines()}
                rowHeight={VIEWER_ROW_HEIGHT}
                overscan={15}
                class="h-full"
              >
                {(entry) => (
                  <div
                    class={`flex h-full items-center whitespace-pre px-2 ${
                      viewerSearch().trim() ? 'bg-amber-500/10' : ''
                    }`}
                  >
                    <span
                      class="w-12 shrink-0 select-none pr-3 text-right text-[11px] tabular-nums opacity-50"
                    >
                      {entry.lineNo}
                    </span>
                    <span>{entry.text || ' '}</span>
                  </div>
                )}
              </VirtualList>
            </div>
          </Show>
        </div>
      </Modal>

      {/* Upload File Modal */}
      <Modal
        open={uploadModalOpen()}
        onClose={() => setUploadModalOpen(false)}
        title="Upload File via SMB"
        width="sm"
        footer={
          <>
            <button type="button" class="btn btn-sm" onClick={() => setUploadModalOpen(false)}>
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-primary btn-sm"
              disabled={uploading() || !uploadShare().trim() || !uploadPickedFile()}
              onClick={handleUploadModalSubmit}
            >
              <Upload class="h-3.5 w-3.5" />
              {uploading() ? 'Uploading…' : 'Upload'}
            </button>
          </>
        }
      >
        <form class="flex flex-col gap-3 text-xs" onSubmit={handleUploadModalSubmit}>
          <label class="flex flex-col gap-1">
            <span class="font-medium">Share</span>
            <input
              type="text"
              list="host-smb-shares-list"
              class="input font-mono"
              placeholder="C$"
              value={uploadShare()}
              onInput={(e) => setUploadShare(e.currentTarget.value)}
            />
            <datalist id="host-smb-shares-list">
              <For each={shares()}>{(sh) => <option value={sh.name} />}</For>
            </datalist>
          </label>
          <label class="flex flex-col gap-1">
            <span class="font-medium">Remote Directory (optional)</span>
            <input
              type="text"
              class="input font-mono"
              placeholder="temp/uploads"
              value={uploadRemoteDir()}
              onInput={(e) => setUploadRemoteDir(e.currentTarget.value)}
            />
          </label>
          <label class="flex flex-col gap-1">
            <span class="font-medium">File</span>
            <input
              type="file"
              class="input text-xs"
              onChange={(e) => setUploadPickedFile(e.currentTarget.files?.[0] || null)}
            />
          </label>
          <button type="submit" class="hidden" aria-hidden="true" />
        </form>
      </Modal>

      {/* Delete Host Confirm */}
      <Confirm
        open={confirmDelete()}
        title="Delete Host"
        message={
          host()
            ? `Are you sure you want to delete "${displayNameOf(host())}"? Services and discovered files will be removed.`
            : ''
        }
        confirmLabel="Delete"
        danger={true}
        onConfirm={handleDeleteHost}
        onCancel={() => setConfirmDelete(false)}
      />
    </div>
  );
}

export default HostScreen;
