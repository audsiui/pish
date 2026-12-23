/** Cross-view notification for settings mutations made in another pane. */

type Listener = (revision: number) => void;

let revision = 0;
const listeners = new Set<Listener>();

export function notifySettingsChanged(): void {
  revision += 1;
  for (const listener of [...listeners]) listener(revision);
}

export function subscribeSettingsChanged(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getSettingsRevision(): number {
  return revision;
}
