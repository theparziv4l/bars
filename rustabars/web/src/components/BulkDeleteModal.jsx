import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import Modal from './Modal.jsx';
import Confirm from './Confirm.jsx';
import { toast } from '../lib/toast.js';

export function BulkDeleteModal(props) {
  const [selectedParents, setSelectedParents] = createSignal(new Set());
  const [selectedChildren, setSelectedChildren] = createSignal(new Set());
  const [confirmOpen, setConfirmOpen] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  const rows = () => props.rows || [];

  createEffect(() => {
    if (props.open) {
      setSelectedParents(new Set());
      setSelectedChildren(new Set());
      setConfirmOpen(false);
      setBusy(false);
    }
  });

  const allSelected = createMemo(() => {
    const list = rows();
    const p = selectedParents();
    return list.length > 0 && list.every((r) => p.has(r.id));
  });

  // Deduplicate children whose parent is also selected so count matches executeDelete.
  const selectedCount = createMemo(() => {
    const pSet = selectedParents();
    const cSet = selectedChildren();
    let count = 0;
    for (const r of rows()) {
      if (pSet.has(r.id)) {
        count += 1;
        continue;
      }
      if (Array.isArray(r.children)) {
        for (const c of r.children) {
          if (cSet.has(c.id)) count += 1;
        }
      }
    }
    return count;
  });

  function toggleAll() {
    if (busy()) return;
    if (allSelected()) {
      setSelectedParents(new Set());
      setSelectedChildren(new Set());
    } else {
      setSelectedParents(new Set(rows().map((r) => r.id)));
      setSelectedChildren(new Set());
    }
  }

  function toggleParent(id) {
    if (busy()) return;
    setSelectedParents((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function toggleChild(id) {
    if (busy()) return;
    setSelectedChildren((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  async function executeDelete() {
    setConfirmOpen(false);
    const parentIds = [];
    const childIds = [];
    const pSet = selectedParents();
    const cSet = selectedChildren();

    for (const r of rows()) {
      if (pSet.has(r.id)) {
        parentIds.push(r.id);
        continue;
      }
      if (Array.isArray(r.children)) {
        for (const c of r.children) {
          if (cSet.has(c.id)) childIds.push(c.id);
        }
      }
    }

    setBusy(true);
    try {
      const res = await (props.onDelete ? props.onDelete(parentIds, childIds) : null);
      const failed = Number(res?.failed || 0);
      if (failed > 0) {
        toast.error(`${failed} failed`);
      } else {
        toast.info('Deleted');
      }
    } catch (err) {
      toast.error(err?.message || 'Delete failed');
    } finally {
      setBusy(false);
      if (props.onClose) props.onClose(true);
    }
  }

  return (
    <>
      <Modal
        open={props.open}
        onClose={() => {
          if (!busy() && props.onClose) props.onClose(false);
        }}
        title={props.title || 'Delete Selected'}
        width="md"
        footer={
          <>
            <button
              type="button"
              class="btn btn-sm"
              disabled={busy()}
              onClick={() => props.onClose && props.onClose(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              class="btn btn-danger btn-sm"
              disabled={busy() || selectedCount() === 0}
              onClick={() => setConfirmOpen(true)}
            >
              {busy() ? 'Deleting...' : `Delete Selected (${selectedCount()})`}
            </button>
          </>
        }
      >
        <div class="flex flex-col gap-2">
          <label class="flex cursor-pointer items-center gap-2 border-b pb-2 text-sm font-medium" style={{ 'border-color': 'var(--border)' }}>
            <input
              type="checkbox"
              checked={allSelected()}
              disabled={busy() || rows().length === 0}
              onChange={toggleAll}
            />
            <span>Select all</span>
          </label>

          <Show
            when={rows().length > 0}
            fallback={
              <div class="py-6 text-center text-sm" style={{ color: 'var(--text-muted)' }}>
                Nothing to delete
              </div>
            }
          >
            <div class="flex flex-col gap-1">
              <For each={rows()}>
                {(row) => {
                  const parentChecked = () => selectedParents().has(row.id);
                  return (
                    <div class="flex flex-col gap-0.5">
                      <label class="flex cursor-pointer items-center gap-2 rounded px-1 py-1 text-sm hover:bg-[var(--surface-2)]">
                        <input
                          type="checkbox"
                          checked={parentChecked()}
                          disabled={busy()}
                          onChange={() => toggleParent(row.id)}
                        />
                        <span class="truncate font-medium">{row.label}</span>
                        <Show when={row.subtitle}>
                          <span class="truncate text-xs" style={{ color: 'var(--text-muted)' }}>
                            {row.subtitle}
                          </span>
                        </Show>
                      </label>
                      <Show when={Array.isArray(row.children) && row.children.length > 0}>
                        <div class="ml-6 flex flex-col gap-0.5">
                          <For each={row.children}>
                            {(child) => {
                              const childChecked = () => parentChecked() || selectedChildren().has(child.id);
                              return (
                                <label
                                  class={`flex items-center gap-2 rounded px-1 py-0.5 text-xs ${
                                    parentChecked() ? 'opacity-60' : 'cursor-pointer hover:bg-[var(--surface-2)]'
                                  }`}
                                >
                                  <input
                                    type="checkbox"
                                    checked={childChecked()}
                                    disabled={busy() || parentChecked()}
                                    onChange={() => toggleChild(child.id)}
                                  />
                                  <span class="truncate">{child.label}</span>
                                </label>
                              );
                            }}
                          </For>
                        </div>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </div>
          </Show>
        </div>
      </Modal>

      <Confirm
        open={confirmOpen()}
        title="Confirm Delete"
        message={`Delete ${selectedCount()} selected?`}
        confirmLabel="Yes"
        cancelLabel="No"
        danger
        onConfirm={executeDelete}
        onCancel={() => setConfirmOpen(false)}
      />
    </>
  );
}

export default BulkDeleteModal;
