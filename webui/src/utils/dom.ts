/** Focus the chat composer textarea; returns false when it is not rendered. */
export function focusComposerInput(): boolean {
  const input = document.querySelector<HTMLTextAreaElement>('.pish-sender textarea');
  if (!input) return false;
  input.focus();
  return true;
}
