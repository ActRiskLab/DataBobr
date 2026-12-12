import {useCallback, useState, useEffect, useRef, type ReactNode} from 'react';
import {invoke} from '@tauri-apps/api/core';
import {listen} from '@tauri-apps/api/event';
import {UpdateContext, type UpdateCheckResult} from './UpdateContext';
import {toErrorMessage} from '@/utils/errors';
import {useTabularisClient} from '@/hooks/useTabularisClient';
import type {SessionNegotiation} from '@/api/session';

interface UpdateProviderProps {
    readonly children: ReactNode;
    readonly session?: SessionNegotiation | null;
}

export const UpdateProvider = ({children, session = null}: UpdateProviderProps) => {
    const client = useTabularisClient();
    const nativeUpdater = session?.capabilities.nativeUpdater ?? true;
    const updaterMode = nativeUpdater ? 'native' : 'server-managed';
    const serverInfo = session
        ? {version: session.serverVersion, build: session.serverBuild}
        : null;
    const [availableUpdate, setAvailableUpdate] = useState<UpdateCheckResult | null>(null);
    const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
    const [isChecking, setIsChecking] = useState(false);
    const [isDownloading, setIsDownloading] = useState(false);
    const [downloadProgress, setDownloadProgress] = useState(0);
    const [error, setError] = useState<string | null>(null);
    const [isUpToDate, setIsUpToDate] = useState(false);
    const [installationSource, setInstallationSource] = useState<string | null>(null);
    // Checks can overlap (the startup check and a manual one). Only the latest
    // check may write its result and clear isChecking. A manual check replaces a
    // running background check, while a background check never starts while
    // another check runs, so it cannot replace a manual result.
    const latestCheckRef = useRef(0);
    const runningCheckRef = useRef<'background' | 'manual' | null>(null);

    // Native updater events do not exist in browser-hosted sessions.
    useEffect(() => {
        if (!nativeUpdater) return;

        const unlistenProgress = listen<number>('update-progress', (event) => {
            setDownloadProgress(event.payload);
        });

        const unlistenInstalling = listen('update-installing', () => {
            setDownloadProgress(100);
        });

        return () => {
            unlistenProgress.then((fn) => fn());
            unlistenInstalling.then((fn) => fn());
        };
    }, [nativeUpdater]);

    const checkForUpdates = useCallback(
        async (force = false) => {
            if (!nativeUpdater) return;
            const running = runningCheckRef.current;
            if (running === 'manual' || (running && !force)) return;

            const check = ++latestCheckRef.current;
            const isLatest = () => check === latestCheckRef.current;
            runningCheckRef.current = force ? 'manual' : 'background';
            setIsChecking(true);
            setError(null);
            setIsUpToDate(false);
            try {
                const result = await invoke<UpdateCheckResult>('check_for_updates', {
                    force,
                });
                if (!isLatest()) return;
                setAvailableUpdate(result.hasUpdate ? result : null);
                if (result.hasUpdate) {
                    // A manual check (force) always surfaces an available update. Only a
                    // background check honours a previous "remind me later" dismissal,
                    // otherwise the button would keep reporting "up to date" forever once
                    // a version has been dismissed.
                    let dismissed = false;
                    if (!force) {
                        const config = await client.call('get_config', undefined);
                        if (!isLatest()) return;
                        dismissed = config.lastDismissedVersion === result.latestVersion;
                    }

                    if (dismissed) {
                        setUpdateInfo(null);
                        setIsUpToDate(false);
                    } else {
                        setUpdateInfo(result);
                        setIsUpToDate(false);
                    }
                } else {
                    // No update available
                    setUpdateInfo(null);
                    setIsUpToDate(true);
                }
            } catch (err) {
                console.error('Failed to check for updates:', err);
                if (!isLatest()) return;
                setError(toErrorMessage(err));
                setIsUpToDate(false);
            } finally {
                if (isLatest()) {
                    runningCheckRef.current = null;
                    setIsChecking(false);
                }
            }
        },
        [client, nativeUpdater],
    );

    const downloadAndInstall = async () => {
        if (!nativeUpdater) return;

        setIsDownloading(true);
        setDownloadProgress(0);
        setError(null);
        try {
            await invoke('download_and_install_update');
            // The application restarts automatically after installation.
        } catch (err) {
            console.error('Failed to download/install update:', err);
            setError(toErrorMessage(err));
            setIsDownloading(false);
        }
    };

    const dismissUpdate = async () => {
        if (updateInfo) {
            await client.call('save_config', {
                config: {lastDismissedVersion: updateInfo.latestVersion},
            });
            setUpdateInfo(null);
        }
    };

    // Automatic startup update checks are disabled in DataBobr (air-gap default);
    // still detect the local installation source so InfoTab and the app menu know
    // whether this build is package-managed.
    useEffect(() => {
        if (!nativeUpdater) return;
        let cancelled = false;
        client
            .call('get_installation_source', undefined)
            .then((source) => {
                if (!cancelled) setInstallationSource(source ?? null);
            })
            .catch((err) => {
                console.error('Failed to detect installation source:', err);
            });
        return () => {
            cancelled = true;
        };
    }, [client, nativeUpdater]);

    return (
        <UpdateContext.Provider
            value={{
                availableUpdate,
                updateInfo,
                isChecking,
                isDownloading,
                downloadProgress,
                checkForUpdates,
                downloadAndInstall,
                showAvailableUpdate: () => setUpdateInfo(availableUpdate),
                dismissUpdate,
                error,
                isUpToDate,
                installationSource,
                updaterMode,
                serverInfo,
            }}
        >
            {children}
        </UpdateContext.Provider>
    );
};
