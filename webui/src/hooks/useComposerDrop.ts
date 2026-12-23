import { useCallback, useEffect, useRef, useState, type DragEvent as ReactDragEvent } from 'react';
import { dragCarriesFiles } from '../utils/drag';

interface UseComposerDropOptions {
  authReady: boolean;
  canAcceptFiles: boolean;
  onFiles: (files: FileList | File[]) => Promise<void> | void;
}

export function useComposerDrop({ authReady, canAcceptFiles, onFiles }: UseComposerDropOptions) {
  const [draggingFiles, setDraggingFiles] = useState(false);
  const dragDepthRef = useRef(0);

  useEffect(() => {
    if (canAcceptFiles) return;
    dragDepthRef.current = 0;
    // Leaving an accepting state (session switch/clarify) must clear the overlay.
    // eslint-disable-next-line react/set-state-in-effect
    setDraggingFiles(false);
  }, [canAcceptFiles]);

  useEffect(() => {
    if (!draggingFiles) return;
    const cancel = () => {
      dragDepthRef.current = 0;
      setDraggingFiles(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') cancel();
    };
    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('blur', cancel);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('blur', cancel);
    };
  }, [draggingFiles]);

  useEffect(() => {
    if (!authReady) return;
    const preventFileNavigation = (event: DragEvent) => {
      if (dragCarriesFiles(event.dataTransfer?.types ?? [])) event.preventDefault();
    };
    window.addEventListener('dragover', preventFileNavigation);
    window.addEventListener('drop', preventFileNavigation);
    return () => {
      window.removeEventListener('dragover', preventFileNavigation);
      window.removeEventListener('drop', preventFileNavigation);
    };
  }, [authReady]);

  const onDragEnter = useCallback(
    (event: ReactDragEvent<HTMLElement>) => {
      if (!dragCarriesFiles(event.dataTransfer.types)) return;
      event.preventDefault();
      if (!canAcceptFiles) return;
      dragDepthRef.current += 1;
      if (!draggingFiles) setDraggingFiles(true);
    },
    [canAcceptFiles, draggingFiles],
  );

  const onDragOver = useCallback(
    (event: ReactDragEvent<HTMLElement>) => {
      if (!dragCarriesFiles(event.dataTransfer.types)) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = canAcceptFiles ? 'copy' : 'none';
    },
    [canAcceptFiles],
  );

  const onDragLeave = useCallback(
    (event: ReactDragEvent<HTMLElement>) => {
      if (!canAcceptFiles || !draggingFiles) return;
      if (!dragCarriesFiles(event.dataTransfer.types)) return;
      dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
      if (dragDepthRef.current === 0) setDraggingFiles(false);
    },
    [canAcceptFiles, draggingFiles],
  );

  const onDrop = useCallback(
    (event: ReactDragEvent<HTMLElement>) => {
      const files = event.dataTransfer.files;
      if (files.length === 0 && !dragCarriesFiles(event.dataTransfer.types)) return;
      event.preventDefault();
      dragDepthRef.current = 0;
      setDraggingFiles(false);
      if (!canAcceptFiles || files.length === 0) return;
      void onFiles(files);
    },
    [canAcceptFiles, onFiles],
  );

  const reset = useCallback(() => {
    dragDepthRef.current = 0;
    setDraggingFiles(false);
  }, []);

  return {
    draggingFiles,
    reset,
    handlers: { onDragEnter, onDragOver, onDragLeave, onDrop },
  };
}
