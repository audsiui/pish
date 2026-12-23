import { useCallback, useEffect, useRef } from 'react';
import { clearAllDrafts } from '../draftStore';
import { resetRestartState } from '../restartStore';

interface SessionResetTargets {
  resetConversation: () => void;
  resetSubagents: () => void;
  resetProcesses: () => void;
  resetNotifications: () => void;
  resetAttachments: () => void;
  resetSubmissionState: () => void;
  resetTransientUi: () => void;
}

/**
 * Single reset path shared by login, auth-loss and logout so session-scoped
 * state cannot drift between them.
 */
export function useSessionReset(targets: SessionResetTargets) {
  const targetsRef = useRef(targets);
  useEffect(() => {
    targetsRef.current = targets;
  });
  return useCallback((options: { clearDrafts: boolean }) => {
    const current = targetsRef.current;
    current.resetConversation();
    current.resetSubagents();
    current.resetProcesses();
    current.resetNotifications();
    current.resetAttachments();
    current.resetSubmissionState();
    current.resetTransientUi();
    if (options.clearDrafts) clearAllDrafts();
    resetRestartState();
  }, []);
}
