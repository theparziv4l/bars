import Modal from './Modal.jsx';

export function Confirm(props) {
  return (
    <Modal
      open={props.open}
      onClose={props.onCancel}
      title={props.title || 'Confirm'}
      width="sm"
      footer={
        <>
          <button
            type="button"
            class="btn btn-sm"
            onClick={() => props.onCancel && props.onCancel()}
          >
            {props.cancelLabel || 'Cancel'}
          </button>
          <button
            type="button"
            class={props.danger ? 'btn btn-danger btn-sm' : 'btn btn-primary btn-sm'}
            onClick={() => props.onConfirm && props.onConfirm()}
          >
            {props.confirmLabel || 'Confirm'}
          </button>
        </>
      }
    >
      <p class="text-sm" style={{ color: 'var(--text)' }}>
        {props.message}
      </p>
    </Modal>
  );
}

export default Confirm;
