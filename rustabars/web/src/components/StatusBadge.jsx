const STATUS_STYLES = {
  completed: 'bg-emerald-500/15 text-emerald-700 border-emerald-500/40 dark:bg-emerald-950 dark:text-emerald-300 dark:border-emerald-500/60',
  active: 'bg-emerald-500/15 text-emerald-700 border-emerald-500/40 dark:bg-emerald-950 dark:text-emerald-300 dark:border-emerald-500/60',
  running: 'bg-blue-500/15 text-blue-700 border-blue-500/40 dark:bg-blue-950 dark:text-blue-300 dark:border-blue-500/60',
  failed: 'bg-red-500/15 text-red-700 border-red-500/40 dark:bg-red-950 dark:text-red-300 dark:border-red-500/60',
  timeout: 'bg-amber-500/15 text-amber-700 border-amber-500/40 dark:bg-amber-950 dark:text-amber-300 dark:border-amber-500/60',
  paused: 'bg-amber-500/15 text-amber-700 border-amber-500/40 dark:bg-amber-950 dark:text-amber-300 dark:border-amber-500/60',
  pending: 'bg-zinc-500/15 text-zinc-700 border-zinc-500/40 dark:bg-zinc-800 dark:text-zinc-300 dark:border-zinc-600',
  cancelled: 'bg-zinc-500/15 text-zinc-700 border-zinc-500/40 dark:bg-zinc-800 dark:text-zinc-300 dark:border-zinc-600',
  skipped: 'bg-zinc-500/15 text-zinc-700 border-zinc-500/40 dark:bg-zinc-800 dark:text-zinc-300 dark:border-zinc-600',
  planning: 'bg-zinc-500/15 text-zinc-700 border-zinc-500/40 dark:bg-zinc-800 dark:text-zinc-300 dark:border-zinc-600',
  archived: 'bg-zinc-500/15 text-zinc-700 border-zinc-500/40 dark:bg-zinc-800 dark:text-zinc-300 dark:border-zinc-600',
};

function formatLabel(status) {
  const s = String(status || '').replace(/_/g, ' ').trim();
  if (!s) return 'Unknown';
  return s.charAt(0).toUpperCase() + s.slice(1);
}

export function StatusBadge(props) {
  const key = () => String(props.status || '').toLowerCase();
  const colorClass = () => STATUS_STYLES[key()] || STATUS_STYLES.pending;
  const sizeClass = () =>
    props.size === 'xs'
      ? 'px-1.5 py-0 text-[10px] leading-4'
      : props.size === 'md'
        ? 'px-2.5 py-0.5 text-xs'
        : 'px-2 py-0.5 text-[11px] leading-tight';

  return (
    <span
      class={`inline-flex items-center rounded border font-medium whitespace-nowrap ${colorClass()} ${sizeClass()}`}
    >
      {formatLabel(props.status)}
    </span>
  );
}

export default StatusBadge;
