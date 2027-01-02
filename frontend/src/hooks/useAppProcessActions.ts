import { useCallback } from 'react';

interface UseAppProcessActionsOptions {
  torchRunning: boolean;
  launchTorch: () => Promise<void>;
  stopTorch: () => Promise<void>;
  torchLaunchLogPath?: string | null;
  openTorchLogPath: (path: string) => Promise<void>;
  refetchStatus: () => Promise<void>;
}

export function useAppProcessActions({
  torchRunning,
  launchTorch,
  stopTorch,
  torchLaunchLogPath,
  openTorchLogPath,
  refetchStatus,
}: UseAppProcessActionsOptions) {
  const scheduleStatusRefresh = useCallback(() => {
    window.setTimeout(() => {
      void refetchStatus();
    }, 1200);
  }, [refetchStatus]);

  const toggleTorch = useCallback(async () => {
    if (torchRunning) {
      await stopTorch();
    } else {
      await launchTorch();
    }
    await refetchStatus();
    scheduleStatusRefresh();
  }, [launchTorch, refetchStatus, scheduleStatusRefresh, stopTorch, torchRunning]);

  const handleLaunchApp = useCallback(async (appId: string) => {
    if (appId === 'torch' && !torchRunning) {
      await toggleTorch();
    }
  }, [toggleTorch, torchRunning]);

  const handleStopApp = useCallback(async (appId: string) => {
    if (appId === 'torch' && torchRunning) {
      await toggleTorch();
    }
  }, [toggleTorch, torchRunning]);

  const handleOpenLog = useCallback(async (appId: string) => {
    if (appId === 'torch' && torchLaunchLogPath) {
      await openTorchLogPath(torchLaunchLogPath);
    }
  }, [openTorchLogPath, torchLaunchLogPath]);

  return {
    handleLaunchApp,
    handleOpenLog,
    handleStopApp,
  };
}
