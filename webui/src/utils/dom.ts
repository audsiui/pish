/** Focus the chat composer textarea; returns false when it is not rendered. */
export function focusComposerInput(): boolean {
  const input = document.querySelector<HTMLTextAreaElement>('.pish-sender textarea');
  if (!input) return false;
  input.focus();
  return true;
}

/**
 * True when an aria-modal dialog actually has layout. antd keeps closed modals
 * and drawers in the DOM with `display: none`, so checking only their class
 * names or ARIA attributes would treat a hidden overlay as open.
 */
export function hasVisibleDialog(): boolean {
  return Array.from(
    document.querySelectorAll<HTMLElement>('[role="dialog"][aria-modal="true"]'),
  ).some((dialog) => dialog.getClientRects().length > 0);
}
