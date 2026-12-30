const NO_UNAUTH_REDIRECT = new Set(['/api/auth/login', '/api/auth/status']);

function buildQuery(params = {}) {
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null || v === '') continue;
    if (Array.isArray(v)) {
      for (const item of v) {
        if (item !== undefined && item !== null && item !== '') {
          sp.append(k, String(item));
        }
      }
    } else {
      sp.set(k, String(v));
    }
  }
  const qs = sp.toString();
  return qs ? `?${qs}` : '';
}

function handleUnauthorized(path, res) {
  const basePath = path.split('?')[0];
  if (res.status === 401 && !NO_UNAUTH_REDIRECT.has(basePath)) {
    window.dispatchEvent(new Event('auth:unauthorized'));
  }
}

async function parseError(res) {
  const text = await res.text().catch(() => '');
  if (text) {
    try {
      const json = JSON.parse(text);
      if (json && typeof json.error === 'string' && json.error) {
        return json.error;
      }
    } catch {
      return text;
    }
  }
  return res.statusText || `HTTP ${res.status}`;
}

async function request(method, path, body) {
  const init = {
    method,
    credentials: 'same-origin',
    headers: {},
  };
  if (body !== undefined) {
    init.headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(body);
  }
  const res = await fetch(path, init);
  if (!res.ok) {
    handleUnauthorized(path, res);
    const err = new Error(await parseError(res));
    err.status = res.status;
    throw err;
  }
  if (res.status === 204) return null;
  const ct = res.headers.get('content-type') || '';
  if (ct.includes('application/json')) {
    return res.json();
  }
  return res.text();
}

function extractFilename(disposition, fallbackName) {
  if (disposition) {
    const utf8Match = disposition.match(/filename\*\s*=\s*UTF-8''([^;]+)/i);
    if (utf8Match) {
      try {
        return decodeURIComponent(utf8Match[1].trim());
      } catch {
        // fall through
      }
    }
    const plainMatch = disposition.match(/filename\s*=\s*(?:"([^"]+)"|([^;]+))/i);
    if (plainMatch) {
      return (plainMatch[1] || plainMatch[2]).trim();
    }
  }
  return fallbackName || 'download';
}

export const api = {
  get: (path) => request('GET', path),
  post: (path, body) => request('POST', path, body),
  put: (path, body) => request('PUT', path, body),
  del: (path) => request('DELETE', path),

  async uploadRaw(path, fileOrBlob, headers = {}) {
    const res = await fetch(path, {
      method: 'POST',
      credentials: 'same-origin',
      headers,
      body: fileOrBlob,
    });
    if (!res.ok) {
      handleUnauthorized(path, res);
      const err = new Error(await parseError(res));
      err.status = res.status;
      throw err;
    }
    const ct = res.headers.get('content-type') || '';
    return ct.includes('application/json') ? res.json() : res.text();
  },

  async download(path, fallbackName) {
    const res = await fetch(path, {
      method: 'GET',
      credentials: 'same-origin',
    });
    if (!res.ok) {
      handleUnauthorized(path, res);
      const err = new Error(await parseError(res));
      err.status = res.status;
      throw err;
    }
    const blob = await res.blob();
    const filename = extractFilename(res.headers.get('content-disposition'), fallbackName);
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    return filename;
  },
};

export const authApi = {
  status: () => api.get('/api/auth/status'),
  login: (token) => api.post('/api/auth/login', { token }),
  logout: () => api.post('/api/auth/logout'),
};

export const uiApi = {
  getLook: () => api.get('/api/ui/look'),
  setLook: (theme, zoom) => api.put('/api/ui/look', { theme, zoom }),
  running: () => api.get('/api/running'),
};

export const projectsApi = {
  list: (params) => api.get(`/api/projects${buildQuery(params)}`),
  create: (data) => api.post('/api/projects', data),
  get: (id) => api.get(`/api/projects/${id}`),
  update: (id, patch) => api.put(`/api/projects/${id}`, patch),
  delete: (id) => api.del(`/api/projects/${id}`),
  exportProject: (id, fallbackName) => api.download(`/api/projects/${id}/export`, fallbackName),
  importProject: (doc) => api.post('/api/projects/import', doc),
  exportServices: (id) => api.post(`/api/projects/${id}/export-services`),
  exportIps: (id, hostIds) => api.post(`/api/projects/${id}/export-ips`, hostIds ? { host_ids: hostIds } : {}),
  scriptScan: (id, data = {}) => api.post(`/api/projects/${id}/script-scan`, data),
  getSmbCredentials: (id) => api.get(`/api/projects/${id}/smb-credentials`),
  saveSmbCredentials: (id, creds) => api.put(`/api/projects/${id}/smb-credentials`, creds),
};

export const adDomainsApi = {
  list: (projectId) => api.get(`/api/projects/${projectId}/ad-domains`),
  create: (projectId, data) => api.post(`/api/projects/${projectId}/ad-domains`, data),
  update: (id, patch) => api.put(`/api/ad-domains/${id}`, patch),
  delete: (id) => api.del(`/api/ad-domains/${id}`),
  setDnsServers: (projectId, text) => api.put(`/api/projects/${projectId}/dns-servers`, { text }),
  resolve: (id) => api.post(`/api/ad-domains/${id}/resolve`),
};

export const hostsApi = {
  list: (projectId, params) => api.get(`/api/projects/${projectId}/hosts${buildQuery(params)}`),
  tags: (projectId) => api.get(`/api/projects/${projectId}/host-tags`),
  filterOptions: (projectId) => api.get(`/api/projects/${projectId}/host-filter-options`),
  create: (projectId, data) => api.post(`/api/projects/${projectId}/hosts`, data),
  bulkScope: (hostIds, excluded) => api.post('/api/hosts/bulk-scope', { host_ids: hostIds, excluded }),
  get: (id) => api.get(`/api/hosts/${id}`),
  update: (id, patch) => api.put(`/api/hosts/${id}`, patch),
  delete: (id) => api.del(`/api/hosts/${id}`),
  timeline: (id, limit = 100) => api.get(`/api/hosts/${id}/timeline${buildQuery({ limit })}`),
  addService: (hostId, data) => api.post(`/api/hosts/${hostId}/services`, data),
  scriptScan: (hostId, data = {}) => api.post(`/api/hosts/${hostId}/script-scan`, data),
};

export const filesApi = {
  tree: (hostId) => api.get(`/api/hosts/${hostId}/files/tree`),
  shares: (hostId) => api.get(`/api/hosts/${hostId}/files/shares`),
  smbCredentials: (hostId) => api.get(`/api/hosts/${hostId}/smb-credentials`),
  details: (fileId) => api.get(`/api/files/${fileId}`),
  text: (fileId) => api.get(`/api/files/${fileId}/text`),
  download: (fileId, fallbackName) => api.download(`/api/files/${fileId}/download`, fallbackName),
  fetch: (hostId, data) => api.post(`/api/hosts/${hostId}/files/fetch`, data),
  upload: (hostId, file, meta = {}) => {
    const headers = {
      'Content-Type': 'application/octet-stream',
      'X-Smb-Share': encodeURIComponent(meta.share || ''),
      'X-Smb-Remote-Dir': encodeURIComponent(meta.remote_dir ?? meta.remoteDir ?? ''),
      'X-Smb-Filename': encodeURIComponent(meta.filename || file.name || ''),
    };
    if (meta.username !== undefined && meta.username !== '') {
      headers['X-Smb-User'] = encodeURIComponent(meta.username);
    }
    if (meta.password !== undefined && meta.password !== '') {
      headers['X-Smb-Password'] = encodeURIComponent(meta.password);
    }
    if (meta.domain !== undefined && meta.domain !== '') {
      headers['X-Smb-Domain'] = encodeURIComponent(meta.domain);
    }
    return api.uploadRaw(`/api/hosts/${hostId}/files/upload`, file, headers);
  },
};

export const checklistsApi = {
  listGroups: (projectId) => api.get(`/api/checklists/groups${buildQuery({ project_id: projectId })}`),
  getGroup: (id) => api.get(`/api/checklists/groups/${id}`),
  createGroup: (data) => api.post('/api/checklists/groups', data),
  updateGroup: (id, patch) => api.put(`/api/checklists/groups/${id}`, patch),
  deleteGroup: (id, hard = false) => api.del(`/api/checklists/groups/${id}${buildQuery({ hard })}`),
  bulkDeleteGroups: (ids, hard = false) => api.post('/api/checklists/groups/bulk-delete', { ids, hard }),
  importTemplates: (projectId, templateGroupIds, adDomainId) =>
    api.post(`/api/projects/${projectId}/checklists/import-templates`, {
      template_group_ids: templateGroupIds,
      ...(adDomainId != null ? { ad_domain_id: adDomainId } : {}),
    }),
  exportChecklists: (params, fallbackName) => api.download(`/api/checklists/export${buildQuery(params)}`, fallbackName),
  importChecklists: (params, json) => api.post(`/api/checklists/import${buildQuery(params)}`, json),
  createItem: (groupId, data) => api.post(`/api/checklists/groups/${groupId}/items`, data),
  getItem: (id) => api.get(`/api/checklists/items/${id}`),
  updateItem: (id, patch) => api.put(`/api/checklists/items/${id}`, patch),
  deleteItem: (id, hard = false) => api.del(`/api/checklists/items/${id}${buildQuery({ hard })}`),
  bulkDeleteItems: (ids, hard = false) => api.post('/api/checklists/items/bulk-delete', { ids, hard }),
  testRegex: (patterns, sample) => api.post('/api/checklists/regex-test', { patterns, sample }),
};

export const executionsApi = {
  start: (data) => api.post('/api/executions', data),
  bulkStart: (itemIds) => api.post('/api/executions/bulk', { item_ids: itemIds }),
  get: (id) => api.get(`/api/executions/${id}`),
  history: (itemId) => api.get(`/api/items/${itemId}/executions`),
  cancel: (id) => api.post(`/api/executions/${id}/cancel`),
  cancelBatch: (id) => api.post(`/api/executions/${id}/cancel-batch`),
  delete: (id) => api.del(`/api/executions/${id}`),
};

export const flowsApi = {
  list: (projectId) => api.get(`/api/flows${buildQuery({ project_id: projectId })}`),
  create: (data) => api.post('/api/flows', data),
  get: (id) => api.get(`/api/flows/${id}`),
  update: (id, patch) => api.put(`/api/flows/${id}`, patch),
  saveGraph: (id, steps, edges) => api.put(`/api/flows/${id}/graph`, { steps, edges }),
  delete: (id) => api.del(`/api/flows/${id}`),
  bulkDelete: (ids) => api.post('/api/flows/bulk-delete', { ids }),
  importTemplates: (projectId, flowIds, adDomainId) =>
    api.post(`/api/projects/${projectId}/flows/import-templates`, {
      flow_ids: flowIds,
      ...(adDomainId != null ? { ad_domain_id: adDomainId } : {}),
    }),
  exportFlows: (params, fallbackName) => api.download(`/api/flows/export${buildQuery(params)}`, fallbackName),
  importFlows: (params, json) => api.post(`/api/flows/import${buildQuery(params)}`, json),
  start: (id, data = {}) => api.post(`/api/flows/${id}/start`, data),
  runs: (id) => api.get(`/api/flows/${id}/runs`),
  getRun: (runId) => api.get(`/api/flow-runs/${runId}`),
  pauseRun: (runId) => api.post(`/api/flow-runs/${runId}/pause`),
  resumeRun: (runId) => api.post(`/api/flow-runs/${runId}/resume`),
  cancelRun: (runId) => api.post(`/api/flow-runs/${runId}/cancel`),
};

export const variablesApi = {
  list: (projectId) => api.get(`/api/projects/${projectId}/variables`),
  upsert: (projectId, data) => api.post(`/api/projects/${projectId}/variables`, data),
  delete: (id) => api.del(`/api/variables/${id}`),
  bulkDelete: (ids) => api.post('/api/variables/bulk-delete', { ids }),
  importLibrary: (projectId, variableIds, adDomainId) =>
    api.post(`/api/projects/${projectId}/variables/import-library`, {
      variable_ids: variableIds,
      ...(adDomainId != null ? { ad_domain_id: adDomainId } : {}),
    }),
};

export const libraryApi = {
  listVariables: () => api.get('/api/library/variables'),
  createVariable: (data) => api.post('/api/library/variables', data),
  updateVariable: (id, patch) => api.put(`/api/library/variables/${id}`, patch),
  deleteVariable: (id) => api.del(`/api/library/variables/${id}`),
  bulkDeleteVariables: (ids) => api.post('/api/library/variables/bulk-delete', { ids }),
  exportVariables: (fallbackName) => api.download('/api/library/variables/export', fallbackName),
  importVariables: (json) => api.post('/api/library/variables/import', json),
  exportWhole: (fallbackName) => api.download('/api/library/export', fallbackName),
  importWhole: (json) => api.post('/api/library/import', json),
};

export const searchApi = {
  search: ({ project_id, q, scopes, regex, limit } = {}) => {
    const scopeStr = Array.isArray(scopes) ? scopes.join(',') : scopes;
    return api.get(
      `/api/search${buildQuery({
        project_id,
        q,
        scopes: scopeStr,
        regex: regex ? 'true' : undefined,
        limit,
      })}`
    );
  },
};

export const settingsApi = {
  get: () => api.get('/api/settings'),
  update: (patch) => api.put('/api/settings', patch),
  getMcp: () => api.get('/api/settings/mcp'),
  updateMcp: (patch) => api.put('/api/settings/mcp', patch),
};
