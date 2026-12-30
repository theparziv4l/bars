import { createSignal, lazy, Match, onCleanup, onMount, Suspense, Switch } from 'solid-js';
import { authApi } from './lib/api.js';
import { nav } from './lib/router.js';
import { initLook } from './lib/theme.js';
import { useLive } from './lib/ws.js';
import LoginGate from './components/LoginGate.jsx';
import Shell from './components/Shell.jsx';

const DashboardScreen = lazy(() => import('./screens/DashboardScreen.jsx'));
const ProjectScreen = lazy(() => import('./screens/ProjectScreen.jsx'));
const HostScreen = lazy(() => import('./screens/HostScreen.jsx'));
const FlowViewerScreen = lazy(() => import('./screens/FlowViewerScreen.jsx'));
const FlowEditorScreen = lazy(() => import('./screens/FlowEditorScreen.jsx'));
const LibraryScreen = lazy(() => import('./screens/LibraryScreen.jsx'));
const GroupDetailScreen = lazy(() => import('./screens/GroupDetailScreen.jsx'));
const SearchScreen = lazy(() => import('./screens/SearchScreen.jsx'));
const ExecutionScreen = lazy(() => import('./screens/ExecutionScreen.jsx'));
const SettingsScreen = lazy(() => import('./screens/SettingsScreen.jsx'));

export function App() {
  const live = useLive();
  const [authState, setAuthState] = createSignal('checking'); // 'checking' | 'authed' | 'unauthed'

  async function enterAuthed() {
    setAuthState('authed');
    live.connect();
    await initLook();
  }

  function handleUnauthorized() {
    live.disconnect();
    setAuthState('unauthed');
  }

  onMount(async () => {
    window.addEventListener('auth:unauthorized', handleUnauthorized);
    try {
      const res = await authApi.status();
      if (res && res.authenticated) {
        await enterAuthed();
      } else {
        setAuthState('unauthed');
      }
    } catch {
      setAuthState('unauthed');
    }
  });

  onCleanup(() => {
    window.removeEventListener('auth:unauthorized', handleUnauthorized);
    live.disconnect();
  });

  return (
    <Switch>
      <Match when={authState() === 'checking'}>
        <div
          class="flex min-h-screen items-center justify-center text-sm"
          style={{ 'background-color': 'var(--bg)', color: 'var(--text-muted)' }}
        >
          Loading...
        </div>
      </Match>
      <Match when={authState() === 'unauthed'}>
        <LoginGate onAuthenticated={enterAuthed} />
      </Match>
      <Match when={authState() === 'authed'}>
        <Shell>
          <Suspense
            fallback={
              <div class="p-4 text-sm" style={{ color: 'var(--text-muted)' }}>
                Loading screen...
              </div>
            }
          >
            <Switch fallback={<DashboardScreen />}>
              <Match when={nav().name === 'dashboard'}>
                <DashboardScreen />
              </Match>
              <Match when={nav().name === 'project'}>
                <ProjectScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'host'}>
                <HostScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'flow-run'}>
                <FlowViewerScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'library'}>
                <LibraryScreen />
              </Match>
              <Match when={nav().name === 'flow-edit'}>
                <FlowEditorScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'group'}>
                <GroupDetailScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'search'}>
                <SearchScreen />
              </Match>
              <Match when={nav().name === 'execution'}>
                <ExecutionScreen id={nav().params.id} />
              </Match>
              <Match when={nav().name === 'settings'}>
                <SettingsScreen />
              </Match>
            </Switch>
          </Suspense>
        </Shell>
      </Match>
    </Switch>
  );
}

export default App;
