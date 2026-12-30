import { ArrowLeft } from 'lucide-solid';
import { back, nav, navigate } from '../lib/router.js';
import OutputViewer from '../components/OutputViewer.jsx';

export function ExecutionScreen() {
  return (
    <div class="flex h-[calc(100vh-5.5rem)] min-h-[420px] flex-col gap-2">
      <div class="flex shrink-0 items-center justify-between gap-2">
        <button
          type="button"
          class="btn btn-sm"
          onClick={() => back()}
        >
          <ArrowLeft class="h-3.5 w-3.5" />
          <span>Back</span>
        </button>
        <span class="font-mono text-xs tabular-nums" style={{ color: 'var(--text-muted)' }}>
          Execution #{Number(nav().params.id)}
        </span>
      </div>

      <div class="min-h-0 flex-1">
        <OutputViewer
          executionId={Number(nav().params.id)}
          onSelectExecution={(id) => navigate('/execution/' + id)}
          onDeleted={() => back()}
        />
      </div>
    </div>
  );
}

export default ExecutionScreen;
