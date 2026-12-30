import { createSignal, onMount, Show } from 'solid-js';
import { Lock } from 'lucide-solid';
import { authApi } from '../lib/api.js';

function cleanTokenFromUrl() {
  const url = new URL(location.href);
  if (!url.searchParams.has('token')) return;
  url.searchParams.delete('token');
  const next = url.pathname + (url.searchParams.toString() ? `?${url.searchParams.toString()}` : '') + url.hash;
  history.replaceState(null, '', next);
}

export function LoginGate(props) {
  const [token, setToken] = createSignal('');
  const [error, setError] = createSignal('');
  const [loading, setLoading] = createSignal(false);

  async function submitToken(raw) {
    const val = String(raw || '').trim();
    if (!val) {
      setError('Enter the startup token.');
      return;
    }
    setLoading(true);
    setError('');
    try {
      await authApi.login(val);
      if (props.onAuthenticated) props.onAuthenticated();
    } catch (err) {
      setError(err?.message || 'Invalid token');
    } finally {
      setLoading(false);
    }
  }

  onMount(() => {
    const urlToken = new URLSearchParams(location.search).get('token');
    if (urlToken) {
      cleanTokenFromUrl();
      submitToken(urlToken);
    }
  });

  function onSubmit(e) {
    e.preventDefault();
    submitToken(token());
  }

  return (
    <div
      class="flex min-h-screen items-center justify-center p-4"
      style={{ 'background-color': 'var(--bg)', color: 'var(--text)' }}
    >
      <div class="card w-full max-w-md p-6">
        <div class="mb-4 flex items-center gap-2 border-b pb-3" style={{ 'border-color': 'var(--border)' }}>
          <Lock class="h-4 w-4" style={{ color: 'var(--accent)' }} />
          <div>
            <h1 class="text-base font-semibold">Rustabars</h1>
            <p class="text-xs" style={{ color: 'var(--text-muted)' }}>
              Enter the access token printed by the server on startup.
            </p>
          </div>
        </div>

        <form class="flex flex-col gap-3" onSubmit={onSubmit}>
          <label class="flex flex-col gap-1 text-xs font-medium" style={{ color: 'var(--text-muted)' }}>
            Access Token
            <input
              type="password"
              class="input font-mono"
              placeholder="Paste startup token"
              value={token()}
              disabled={loading()}
              autocomplete="off"
              autofocus
              onInput={(e) => setToken(e.currentTarget.value)}
            />
          </label>

          <Show when={error()}>
            <div
              class="rounded border px-2.5 py-1.5 text-xs"
              style={{
                'border-color': 'var(--danger)',
                color: 'var(--danger)',
                'background-color': 'color-mix(in srgb, var(--danger) 10%, transparent)',
              }}
            >
              {error()}
            </div>
          </Show>

          <button type="submit" class="btn btn-primary w-full" disabled={loading()}>
            {loading() ? 'Authenticating...' : 'Unlock'}
          </button>
        </form>
      </div>
    </div>
  );
}

export default LoginGate;
