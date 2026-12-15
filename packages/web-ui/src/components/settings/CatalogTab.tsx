import {useCallback, useEffect, useId, useState} from 'react';
import {useTranslation} from 'react-i18next';
import {
    BookOpen,
    Database,
    RefreshCw,
    Search,
    Trash2,
    KeyRound,
    AlertTriangle,
    CheckCircle2,
} from 'lucide-react';
import clsx from 'clsx';
import {useSettings} from '@/hooks/useSettings';
import {useTabularisClient} from '@/hooks/useTabularisClient';
import {useAlert} from '@/hooks/useAlert';
import {SettingRow, SettingSection} from './SettingControls';
import type {
    CatalogSearchHit,
    CatalogSourceStatus,
    CatalogStatus,
} from '@/api/contract';

function SourceStatusBadge({status}: {status: CatalogSourceStatus | undefined}) {
    const {t} = useTranslation();
    if (!status) return null;

    const labelMap: Record<string, string> = {
        synced: t('settings.catalogs.statusSynced', {defaultValue: 'Synced'}),
        degraded: t('settings.catalogs.statusDegraded', {defaultValue: 'Degraded (offline cache)'}),
        idle: t('settings.catalogs.statusIdle', {defaultValue: 'Not synced yet'}),
        unconfigured: t('settings.catalogs.statusUnconfigured', {defaultValue: 'Not configured'}),
    };

    const isOk = status.status === 'synced';
    const isDegraded = status.status === 'degraded';

    return (
        <div className="mt-2 rounded-lg border border-default bg-surface px-3 py-2 text-xs space-y-1">
            <div className="flex flex-wrap items-center gap-3">
                <span
                    className={clsx(
                        'inline-flex items-center gap-1.5 font-medium',
                        isOk
                            ? 'text-success'
                            : isDegraded
                              ? 'text-warning'
                              : 'text-muted',
                    )}
                >
                    {isOk ? (
                        <CheckCircle2 size={13} />
                    ) : isDegraded ? (
                        <AlertTriangle size={13} />
                    ) : null}
                    {labelMap[status.status] ?? status.status}
                </span>
                <span className="text-muted">
                    {t('settings.catalogs.cachedEntries', {
                        defaultValue: 'Cached entries: {{count}}',
                        count: status.entryCount,
                    })}
                </span>
                {status.lastSyncedAt && (
                    <span className="text-muted">
                        {t('settings.catalogs.lastSynced', {
                            defaultValue: 'Last synced: {{time}}',
                            time: status.lastSyncedAt,
                        })}
                    </span>
                )}
            </div>
            {status.lastError && (
                <div className="text-error break-words">{status.lastError}</div>
            )}
        </div>
    );
}

export function CatalogTab() {
    const {t} = useTranslation();
    const client = useTabularisClient();
    const {settings, updateSetting} = useSettings();
    const {showAlert} = useAlert();

    const [status, setStatus] = useState<CatalogStatus | null>(null);
    const [syncingOm, setSyncingOm] = useState(false);
    const [syncingConf, setSyncingConf] = useState(false);
    const [clearing, setClearing] = useState(false);

    const [omToken, setOmToken] = useState('');
    const [confToken, setConfToken] = useState('');
    const [spacesDraft, setSpacesDraft] = useState((settings.confluenceSpaces ?? []).join(', '));

    const [searchQuery, setSearchQuery] = useState('');
    const [searchHits, setSearchHits] = useState<CatalogSearchHit[]>([]);
    const [searching, setSearching] = useState(false);

    const omUrlId = useId();
    const omServiceId = useId();
    const omDbId = useId();
    const omTokenId = useId();
    const confUrlId = useId();
    const confSpacesId = useId();
    const confTokenId = useId();
    const searchId = useId();

    const loadStatus = useCallback(async () => {
        try {
            const next = await client.call('get_catalog_status', undefined);
            setStatus(next);
        } catch {
            // Ignore when command isn't reachable yet
        }
    }, [client]);

    useEffect(() => {
        void loadStatus();
    }, [loadStatus]);

    useEffect(() => {
        setSpacesDraft((settings.confluenceSpaces ?? []).join(', '));
    }, [settings.confluenceSpaces]);

    const handleSaveToken = async (source: 'openmetadata' | 'confluence', token: string) => {
        try {
            await client.call('set_catalog_token', {source, token});
            if (source === 'openmetadata') setOmToken('');
            else setConfToken('');
            showAlert(
                t('settings.catalogs.tokenSaved', {
                    defaultValue: 'Catalog token stored in the local secret vault.',
                }),
                {kind: 'success'},
            );
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        }
    };

    const handleDeleteToken = async (source: 'openmetadata' | 'confluence') => {
        try {
            await client.call('delete_catalog_token', {source});
            showAlert(
                t('settings.catalogs.tokenDeleted', {defaultValue: 'Catalog token removed.'}),
                {kind: 'info'},
            );
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        }
    };

    const handleSyncOm = async () => {
        setSyncingOm(true);
        try {
            await client.call('sync_openmetadata_catalog', undefined);
            await loadStatus();
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        } finally {
            setSyncingOm(false);
        }
    };

    const handleSyncConfluence = async () => {
        setSyncingConf(true);
        try {
            await client.call('sync_confluence_catalog', undefined);
            await loadStatus();
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        } finally {
            setSyncingConf(false);
        }
    };

    const handleClearCache = async () => {
        setClearing(true);
        try {
            const next = await client.call('clear_catalog_cache', undefined);
            setStatus(next);
            setSearchHits([]);
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        } finally {
            setClearing(false);
        }
    };

    const handleSearch = async () => {
        setSearching(true);
        try {
            const hits = await client.call('search_catalog', {
                query: searchQuery,
                limit: 20,
            });
            setSearchHits(hits);
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
        } finally {
            setSearching(false);
        }
    };

    return (
        <div>
            <SettingSection
                title={t('settings.catalogs.openmetadataTitle', {defaultValue: 'OpenMetadata'})}
                icon={<Database size={14} className="text-accent" />}
                description={t('settings.catalogs.openmetadataDesc', {
                    defaultValue:
                        'Sync table descriptions, column PII tags, lineage, and glossary terms into the per-session SQLite cache.',
                })}
                action={
                    <button
                        type="button"
                        onClick={() => void handleSyncOm()}
                        disabled={syncingOm}
                        className="inline-flex items-center gap-1.5 rounded-lg bg-accent px-3 py-1.5 text-xs font-medium text-white hover:opacity-90 disabled:opacity-50"
                    >
                        <RefreshCw size={12} className={clsx(syncingOm && 'animate-spin')} />
                        {syncingOm
                            ? t('settings.catalogs.syncing', {defaultValue: 'Syncing...'})
                            : t('settings.catalogs.syncNow', {defaultValue: 'Sync Now'})}
                    </button>
                }
            >
                <SettingRow
                    label={t('settings.catalogs.baseUrl', {defaultValue: 'Server URL'})}
                    description={t('settings.catalogs.openmetadataUrlHint', {
                        defaultValue: 'Intranet OpenMetadata URL (e.g. http://openmetadata.corp:8585)',
                    })}
                    vertical
                >
                    <label htmlFor={omUrlId} className="sr-only">
                        OpenMetadata URL
                    </label>
                    <input
                        id={omUrlId}
                        type="url"
                        value={settings.openmetadataUrl ?? ''}
                        onChange={(e) => void updateSetting('openmetadataUrl', e.target.value)}
                        placeholder="http://openmetadata.corp:8585"
                        className="w-full rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                    />
                </SettingRow>

                <SettingRow
                    label={t('settings.catalogs.filters', {
                        defaultValue: 'Service & Database Filters (optional)',
                    })}
                    vertical
                >
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                        <div>
                            <label htmlFor={omServiceId} className="block text-xs text-muted mb-1">
                                {t('settings.catalogs.serviceName', {defaultValue: 'Service name'})}
                            </label>
                            <input
                                id={omServiceId}
                                type="text"
                                value={settings.openmetadataService ?? ''}
                                onChange={(e) =>
                                    void updateSetting('openmetadataService', e.target.value)
                                }
                                placeholder="greenplum_prod"
                                className="w-full rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                            />
                        </div>
                        <div>
                            <label htmlFor={omDbId} className="block text-xs text-muted mb-1">
                                {t('settings.catalogs.databaseName', {defaultValue: 'Database name'})}
                            </label>
                            <input
                                id={omDbId}
                                type="text"
                                value={settings.openmetadataDatabase ?? ''}
                                onChange={(e) =>
                                    void updateSetting('openmetadataDatabase', e.target.value)
                                }
                                placeholder="analytics"
                                className="w-full rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                            />
                        </div>
                    </div>
                </SettingRow>

                <SettingRow
                    label={t('settings.catalogs.bearerToken', {defaultValue: 'Personal / Bot Token'})}
                    description={t('settings.catalogs.tokenVaultHint', {
                        defaultValue:
                            'Stored in OS keyring or DATABOBR_OPENMETADATA_TOKEN; never written to config.json.',
                    })}
                    vertical
                >
                    <div className="flex flex-wrap items-center gap-2">
                        <label htmlFor={omTokenId} className="sr-only">
                            OpenMetadata token
                        </label>
                        <input
                            id={omTokenId}
                            type="password"
                            value={omToken}
                            onChange={(e) => setOmToken(e.target.value)}
                            placeholder="••••••••••••"
                            className="flex-1 min-w-48 rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                        />
                        <button
                            type="button"
                            onClick={() => void handleSaveToken('openmetadata', omToken)}
                            disabled={!omToken.trim()}
                            className="inline-flex items-center gap-1 rounded-lg border border-default bg-surface-secondary px-3 py-1.5 text-xs font-medium text-primary hover:bg-surface disabled:opacity-50"
                        >
                            <KeyRound size={12} />
                            {t('common.save', {defaultValue: 'Save'})}
                        </button>
                        <button
                            type="button"
                            onClick={() => void handleDeleteToken('openmetadata')}
                            className="inline-flex items-center gap-1 rounded-lg border border-default px-3 py-1.5 text-xs text-muted hover:text-error"
                        >
                            <Trash2 size={12} />
                            {t('common.clear', {defaultValue: 'Clear'})}
                        </button>
                    </div>
                </SettingRow>

                <SourceStatusBadge status={status?.openmetadata} />
            </SettingSection>

            <SettingSection
                title={t('settings.catalogs.confluenceTitle', {
                    defaultValue: 'Atlassian Confluence',
                })}
                icon={<BookOpen size={14} className="text-accent" />}
                description={t('settings.catalogs.confluenceDesc', {
                    defaultValue:
                        'Index internal runbooks and table documentation from Confluence Data Center / Server.',
                })}
                action={
                    <button
                        type="button"
                        onClick={() => void handleSyncConfluence()}
                        disabled={syncingConf}
                        className="inline-flex items-center gap-1.5 rounded-lg bg-accent px-3 py-1.5 text-xs font-medium text-white hover:opacity-90 disabled:opacity-50"
                    >
                        <RefreshCw size={12} className={clsx(syncingConf && 'animate-spin')} />
                        {syncingConf
                            ? t('settings.catalogs.syncing', {defaultValue: 'Syncing...'})
                            : t('settings.catalogs.syncNow', {defaultValue: 'Sync Now'})}
                    </button>
                }
            >
                <SettingRow
                    label={t('settings.catalogs.baseUrl', {defaultValue: 'Server URL'})}
                    vertical
                >
                    <label htmlFor={confUrlId} className="sr-only">
                        Confluence URL
                    </label>
                    <input
                        id={confUrlId}
                        type="url"
                        value={settings.confluenceUrl ?? ''}
                        onChange={(e) => void updateSetting('confluenceUrl', e.target.value)}
                        placeholder="https://confluence.corp"
                        className="w-full rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                    />
                </SettingRow>

                <SettingRow
                    label={t('settings.catalogs.spacesLabel', {
                        defaultValue: 'Space Keys (comma-separated, optional)',
                    })}
                    vertical
                >
                    <label htmlFor={confSpacesId} className="sr-only">
                        Confluence space keys
                    </label>
                    <input
                        id={confSpacesId}
                        type="text"
                        value={spacesDraft}
                        onChange={(e) => {
                            const raw = e.target.value;
                            setSpacesDraft(raw);
                            const spaces = raw
                                .split(',')
                                .map((s) => s.trim())
                                .filter(Boolean);
                            void updateSetting('confluenceSpaces', spaces);
                        }}
                        placeholder="DWH, BI, DATAOPS"
                        className="w-full rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                    />
                </SettingRow>

                <SettingRow
                    label={t('settings.catalogs.bearerToken', {defaultValue: 'Personal Access Token'})}
                    description={t('settings.catalogs.confluenceTokenHint', {
                        defaultValue:
                            'Stored in OS keyring or DATABOBR_CONFLUENCE_TOKEN; never written to config.json.',
                    })}
                    vertical
                >
                    <div className="flex flex-wrap items-center gap-2">
                        <label htmlFor={confTokenId} className="sr-only">
                            Confluence token
                        </label>
                        <input
                            id={confTokenId}
                            type="password"
                            value={confToken}
                            onChange={(e) => setConfToken(e.target.value)}
                            placeholder="••••••••••••"
                            className="flex-1 min-w-48 rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                        />
                        <button
                            type="button"
                            onClick={() => void handleSaveToken('confluence', confToken)}
                            disabled={!confToken.trim()}
                            className="inline-flex items-center gap-1 rounded-lg border border-default bg-surface-secondary px-3 py-1.5 text-xs font-medium text-primary hover:bg-surface disabled:opacity-50"
                        >
                            <KeyRound size={12} />
                            {t('common.save', {defaultValue: 'Save'})}
                        </button>
                        <button
                            type="button"
                            onClick={() => void handleDeleteToken('confluence')}
                            className="inline-flex items-center gap-1 rounded-lg border border-default px-3 py-1.5 text-xs text-muted hover:text-error"
                        >
                            <Trash2 size={12} />
                            {t('common.clear', {defaultValue: 'Clear'})}
                        </button>
                    </div>
                </SettingRow>

                <SourceStatusBadge status={status?.confluence} />
            </SettingSection>

            <SettingSection
                title={t('settings.catalogs.localCacheTitle', {
                    defaultValue: 'Per-Session Offline Cache & Search',
                })}
                icon={<Search size={14} className="text-accent" />}
                description={
                    status
                        ? `${status.cachePath} (Session #${status.sessionId})`
                        : undefined
                }
                action={
                    <button
                        type="button"
                        onClick={() => void handleClearCache()}
                        disabled={clearing}
                        className="inline-flex items-center gap-1.5 rounded-lg border border-default px-3 py-1.5 text-xs text-muted hover:text-error disabled:opacity-50"
                    >
                        <Trash2 size={12} />
                        {t('settings.catalogs.clearCache', {defaultValue: 'Clear Cache'})}
                    </button>
                }
            >
                <div className="py-3 space-y-3">
                    <div className="flex items-center gap-2">
                        <label htmlFor={searchId} className="sr-only">
                            Search local metadata cache
                        </label>
                        <input
                            id={searchId}
                            type="text"
                            value={searchQuery}
                            onChange={(e) => setSearchQuery(e.target.value)}
                            onKeyDown={(e) => {
                                if (e.key === 'Enter') {
                                    void handleSearch();
                                }
                            }}
                            placeholder={t('settings.catalogs.searchPlaceholder', {
                                defaultValue: 'Search cached tables, glossary terms, or Confluence runbooks...',
                            })}
                            className="flex-1 rounded-lg border border-default bg-surface px-3 py-1.5 text-sm text-primary focus:border-focus focus:outline-none"
                        />
                        <button
                            type="button"
                            onClick={() => void handleSearch()}
                            disabled={searching}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-default bg-surface-secondary px-3 py-1.5 text-xs font-medium text-primary hover:bg-surface disabled:opacity-50"
                        >
                            <Search size={12} />
                            {t('common.search', {defaultValue: 'Search'})}
                        </button>
                    </div>

                    {searchHits.length > 0 && (
                        <div className="space-y-2">
                            {searchHits.map((hit, idx) => (
                                <div
                                    key={`${hit.kind}-${hit.title}-${idx}`}
                                    className="rounded-lg border border-default bg-surface px-3 py-2 text-xs space-y-1"
                                >
                                    <div className="flex items-center justify-between gap-2">
                                        <span className="font-medium text-primary">{hit.title}</span>
                                        <span className="rounded bg-surface-secondary px-1.5 py-0.5 text-[11px] uppercase text-muted">
                                            {hit.kind}
                                        </span>
                                    </div>
                                    {hit.subtitle && (
                                        <div className="text-muted">{hit.subtitle}</div>
                                    )}
                                    {hit.snippet && (
                                        <div className="text-secondary">{hit.snippet}</div>
                                    )}
                                </div>
                            ))}
                        </div>
                    )}
                </div>
            </SettingSection>
        </div>
    );
}
