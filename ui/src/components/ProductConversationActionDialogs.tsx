import { useRegisterFocusScope } from '../hooks/useFocusScope';
import type { ProductConversationActionController } from '../hooks/useProductConversationActions';
import { SelectionDialog } from './SelectionDialog';
import { RenameDialog } from './RenameDialog';

export function ProductConversationActionDialogs({
  actions,
}: {
  actions: ProductConversationActionController;
}) {
  useRegisterFocusScope(actions.closeTarget ? 'confirm-dialog' : null);
  return (
    <>
      {actions.closeTarget && (
        <SelectionDialog
          title="Close Conversation"
          className="selection-dialog--compact"
          onClose={actions.cancelClose}
          dismissible={!actions.closeSubmitting}
          ariaBusy={actions.closeSubmitting}
          footer={<>
            <button
              type="button"
              className="selection-dialog__cancel"
              data-selection-dialog-autofocus
              onClick={actions.cancelClose}
              disabled={actions.closeSubmitting}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn-danger"
              onClick={() => void actions.confirmClose()}
              disabled={actions.closeSubmitting}
            >
              Close
            </button>
          </>}
        >
          <p>Close "{actions.closeTarget.presentation.display_name}"? This moves the conversation to read-only History and stops its active work.</p>
          {actions.closeError && <p className="form-error" role="alert">{actions.closeError}</p>}
        </SelectionDialog>
      )}
      {!actions.renameTarget && actions.renameError && (
        <div role="alert" className="error-message">{actions.renameError}</div>
      )}
      <RenameDialog
        visible={actions.renameTarget !== null}
        currentName={actions.renameTarget?.presentation.display_name ?? ''}
        error={actions.renameError}
        onRename={actions.confirmRename}
        onGenerate={actions.generateRename}
        normalizeInput={(value) => value}
        isValidName={(value) => value.trim().length > 0}
        helpText="Enter a title"
        maxLength={200}
        onCancel={actions.cancelRename}
      />
    </>
  );
}
