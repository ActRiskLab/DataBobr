import {useId, useState} from 'react';
import {useTranslation} from 'react-i18next';
import {
    Bot,
    Eye,
    EyeOff,
    Loader2,
    Pin,
    PinOff,
    Plus,
    Send,
    Square,
    Trash2,
    X,
} from 'lucide-react';
import clsx from 'clsx';
import {useDatabase} from '@/hooks/useDatabase';
import {useAgentSession} from '@/hooks/useAgentSession';
import {useAlert} from '@/hooks/useAlert';
import {Select} from '@/components/ui/Select';
import {dispatchAgentOpenSql} from '@/utils/agentEditorBridge';
import type {AgentPhase, SqlProposal} from '@/api/contract';
import {AgentStepTrace} from './AgentStepTrace';
import {AgentQuestionCard} from './AgentQuestionCard';
import {AgentDqReportCard} from './AgentDqReportCard';
import {AgentSqlProposalCard} from './AgentSqlProposalCard';

interface AgentPanelProps {
    onClose: () => void;
    isPinned: boolean;
    onTogglePin: () => void;
}

const PHASE_LABELS: Record<AgentPhase, string> = {
    idle: 'Idle',
    discovering: 'Discovery (Catalog + Code + DB)',
    sizing: 'Preflight Sizing / EXPLAIN',
    probing: 'Exploratory Probing',
    awaiting_user: 'Awaiting your clarification',
    executing: 'Running target SQL',
    auditing: 'Data Quality & JOIN Audit',
    completed: 'Ready',
    cancelled: 'Cancelled',
    error: 'Error',
};

export function AgentPanel({onClose, isPinned, onTogglePin}: AgentPanelProps) {
    const {t} = useTranslation();
    const {showAlert} = useAlert();
    const {
        activeConnectionId,
        activeConnectionName,
        activeDatabaseName,
        activeSchema,
    } = useDatabase();

    const {
        sessions,
        activeSession,
        liveSteps,
        livePhase,
        isRunning,
        error,
        createSession,
        selectSession,
        deleteSession,
        sendMessage,
        answerQuestion,
        cancelRun,
        setRawDataMode,
        applyScriptDiff,
    } = useAgentSession({
        connectionId: activeConnectionId ?? null,
        connectionName: activeConnectionName ?? null,
        database: activeDatabaseName ?? null,
        schema: activeSchema ?? null,
    });

    const [draft, setDraft] = useState('');
    const promptId = useId();
    const rawMode = activeSession?.rawDataMode ?? false;

    const handleSend = () => {
        const text = draft.trim();
        if (!text || isRunning) return;
        setDraft('');
        void sendMessage(text);
    };

    const handleOpenProbeSql = (sql: string, title?: string) => {
        dispatchAgentOpenSql({
            sql,
            title,
            mode: 'new-tab',
            connectionId: activeConnectionId,
            database: activeDatabaseName,
        });
    };

    const handleApplySql = (sql: string, title?: string) => {
        dispatchAgentOpenSql({
            sql,
            title,
            mode: 'apply',
            connectionId: activeConnectionId,
            database: activeDatabaseName,
        });
    };

    const handleApplyFileDiff = async (proposal: SqlProposal) => {
        if (!proposal.folderId || !proposal.relativePath || !proposal.updatedContent) return;
        try {
            await applyScriptDiff(
                proposal.folderId,
                proposal.relativePath,
                proposal.expectedVersion ?? '',
                proposal.updatedContent,
            );
            showAlert(
                t('agent.fileSavedSuccess', {
                    defaultValue: 'Updated script file {{path}}.',
                    path: proposal.relativePath,
                }),
                {kind: 'success'},
            );
        } catch (err) {
            showAlert(String(err), {kind: 'error'});
            throw err;
        }
    };

    const sessionOptions = sessions.map((s) => s.id);
    const sessionLabels = Object.fromEntries(sessions.map((s) => [s.id, s.title]));

    return (
        <div className="flex h-full flex-col bg-elevated text-primary min-h-0">
            {/* Header */}
            <div className="flex items-center justify-between gap-2 border-b border-default px-3 py-2 shrink-0">
                <div className="flex items-center gap-2 min-w-0">
                    <Bot size={16} className="text-accent shrink-0" />
                    <div className="min-w-0">
                        <h2 className="text-xs font-semibold truncate">
                            {t('agent.title', {defaultValue: 'Data Discovery Agent'})}
                        </h2>
                        <div className="text-[11px] text-muted truncate">
                            {activeConnectionName
                                ? `${activeConnectionName}${activeDatabaseName ? ` / ${activeDatabaseName}` : ''}`
                                : t('agent.noConnection', {defaultValue: 'No active connection'})}
                        </div>
                    </div>
                </div>
                <div className="flex items-center gap-1 shrink-0">
                    <button
                        type="button"
                        onClick={() => void createSession()}
                        title={t('agent.newSession', {defaultValue: 'New discovery session'})}
                        aria-label={t('agent.newSession', {defaultValue: 'New discovery session'})}
                        className="rounded p-1 text-muted hover:text-primary hover:bg-surface-secondary"
                    >
                        <Plus size={14} />
                    </button>
                    <button
                        type="button"
                        onClick={onTogglePin}
                        title={
                            isPinned
                                ? t('rightSidebar.unpin', {defaultValue: 'Unpin panel'})
                                : t('rightSidebar.pin', {defaultValue: 'Pin panel'})
                        }
                        aria-label={
                            isPinned
                                ? t('rightSidebar.unpin', {defaultValue: 'Unpin panel'})
                                : t('rightSidebar.pin', {defaultValue: 'Pin panel'})
                        }
                        className="rounded p-1 text-muted hover:text-primary hover:bg-surface-secondary"
                    >
                        {isPinned ? <PinOff size={14} /> : <Pin size={14} />}
                    </button>
                    <button
                        type="button"
                        onClick={onClose}
                        title={t('common.close', {defaultValue: 'Close'})}
                        aria-label={t('common.close', {defaultValue: 'Close'})}
                        className="rounded p-1 text-muted hover:text-primary hover:bg-surface-secondary"
                    >
                        <X size={14} />
                    </button>
                </div>
            </div>

            {/* Session selector + Aggregates / Raw Data privacy toggle */}
            <div className="border-b border-default bg-surface px-3 py-2 space-y-2 shrink-0">
                {sessions.length > 0 && (
                    <div className="flex items-center gap-1.5">
                        <div className="min-w-0 flex-1">
                            <Select
                                ariaLabel={t('agent.sessionSelect', {
                                    defaultValue: 'Discovery session',
                                })}
                                value={activeSession?.id ?? ''}
                                onChange={(id) => {
                                    if (id) void selectSession(id);
                                }}
                                options={sessionOptions}
                                labels={sessionLabels}
                                variant="form"
                            />
                        </div>
                        {activeSession && (
                            <button
                                type="button"
                                onClick={() => void deleteSession(activeSession.id)}
                                title={t('agent.deleteSession', {defaultValue: 'Delete session'})}
                                aria-label={t('agent.deleteSession', {
                                    defaultValue: 'Delete session',
                                })}
                                className="rounded p-1.5 text-muted hover:text-error hover:bg-surface-secondary"
                            >
                                <Trash2 size={13} />
                            </button>
                        )}
                    </div>
                )}

                <div className="flex items-center justify-between gap-2 text-[11px]">
                    <span className="text-muted">
                        {t('agent.dataModeLabel', {defaultValue: 'LLM data visibility:'})}
                    </span>
                    <button
                        type="button"
                        role="switch"
                        aria-checked={rawMode}
                        onClick={() => void setRawDataMode(!rawMode)}
                        className={clsx(
                            'inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-medium transition-colors',
                            rawMode
                                ? 'border-focus bg-surface-secondary text-warning'
                                : 'border-default bg-base text-secondary hover:text-primary',
                        )}
                    >
                        {rawMode ? <Eye size={12} /> : <EyeOff size={12} />}
                        {rawMode
                            ? t('agent.modeRaw', {defaultValue: 'Raw sample (PII masked)'})
                            : t('agent.modeAggregates', {defaultValue: 'Aggregates only'})}
                    </button>
                </div>

                {rawMode && (
                    <div className="rounded border border-default bg-base px-2 py-1 text-[11px] text-warning">
                        {t('agent.rawModeWarning', {
                            defaultValue:
                                'Raw mode active: up to 20 sample rows per probe are sent to the local LLM (PII-tagged columns stay masked).',
                        })}
                    </div>
                )}

                {isRunning && (
                    <div className="flex items-center justify-between gap-2 rounded border border-default bg-base px-2.5 py-1 text-[11px] text-accent">
                        <span className="inline-flex items-center gap-1.5">
                            <Loader2 size={12} className="animate-spin" />
                            {PHASE_LABELS[livePhase] ?? livePhase}
                        </span>
                        <button
                            type="button"
                            onClick={() => void cancelRun()}
                            className="inline-flex items-center gap-1 rounded border border-default px-2 py-0.5 text-[11px] text-error hover:bg-surface-secondary"
                        >
                            <Square size={10} />
                            {t('agent.stop', {defaultValue: 'Stop'})}
                        </button>
                    </div>
                )}
            </div>

            {/* Conversation timeline */}
            <div className="flex-1 overflow-y-auto px-3 py-3 space-y-3 min-h-0">
                {(!activeSession || activeSession.messages.length === 0) && !isRunning && (
                    <div className="rounded-lg border border-default bg-surface p-3 space-y-2 text-xs text-secondary">
                        <div className="font-semibold text-primary">
                            {t('agent.emptyTitle', {
                                defaultValue: 'Data Discovery & DQ Analytics Agent',
                            })}
                        </div>
                        <p className="text-[11px] text-muted leading-relaxed">
                            {t('agent.emptyBody', {
                                defaultValue:
                                    'Describe your task or mart. The agent inspects OpenMetadata, Confluence, and linked .sql/.py scripts, estimates table volume before scanning, asks clarifying questions, builds clean SQL, and audits completeness & JOIN fan-out.',
                            })}
                        </p>
                    </div>
                )}

                {activeSession?.messages.map((msg) => (
                    <div
                        key={msg.id}
                        className={clsx(
                            'rounded-lg px-3 py-2 text-xs space-y-1',
                            msg.role === 'user'
                                ? 'bg-surface-secondary text-primary ml-4'
                                : msg.role === 'system'
                                  ? 'border border-default bg-base text-error'
                                  : 'border border-default bg-base text-primary mr-2',
                        )}
                    >
                        <div className="whitespace-pre-wrap break-words leading-relaxed">
                            {msg.content}
                        </div>
                        {msg.steps.length > 0 && (
                            <AgentStepTrace
                                steps={msg.steps}
                                onOpenSqlInTab={handleOpenProbeSql}
                            />
                        )}
                    </div>
                ))}

                {isRunning && liveSteps.length > 0 && (
                    <div className="rounded-lg border border-default bg-base px-3 py-2">
                        <AgentStepTrace
                            steps={liveSteps}
                            onOpenSqlInTab={handleOpenProbeSql}
                        />
                    </div>
                )}

                {(() => {
                    const proposals =
                        activeSession?.sqlProposals && activeSession.sqlProposals.length > 0
                            ? activeSession.sqlProposals
                            : activeSession?.latestSqlProposal
                              ? [activeSession.latestSqlProposal]
                              : [];
                    return proposals.map((proposal) => (
                        <AgentSqlProposalCard
                            key={proposal.id}
                            proposal={proposal}
                            onApplyToEditor={handleApplySql}
                            onOpenInNewTab={handleOpenProbeSql}
                            onApplyFileDiff={handleApplyFileDiff}
                        />
                    ));
                })()}

                {activeSession?.latestDqReport && (
                    <AgentDqReportCard
                        report={activeSession.latestDqReport}
                        onDiscussIdea={(idea) => {
                            setDraft((prev) => (prev ? `${prev}\n${idea}` : idea));
                        }}
                    />
                )}

                {activeSession?.pendingQuestion && (
                    <AgentQuestionCard
                        question={activeSession.pendingQuestion}
                        disabled={isRunning}
                        onSubmit={answerQuestion}
                    />
                )}

                {error && (
                    <div className="rounded-lg border border-default bg-base px-3 py-2 text-xs text-error break-words">
                        {error}
                    </div>
                )}
            </div>

            {/* Prompt composer */}
            <div className="border-t border-default bg-surface p-3 space-y-2 shrink-0">
                <label htmlFor={promptId} className="sr-only">
                    {t('agent.promptLabel', {defaultValue: 'Ask Data Discovery Agent'})}
                </label>
                <textarea
                    id={promptId}
                    rows={3}
                    value={draft}
                    disabled={isRunning}
                    onChange={(e) => setDraft(e.target.value)}
                    onKeyDown={(e) => {
                        if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                            e.preventDefault();
                            handleSend();
                        }
                    }}
                    placeholder={t('agent.promptPlaceholder', {
                        defaultValue:
                            'Describe the mart, metric, or script to investigate... (Ctrl+Enter to send)',
                    })}
                    className="w-full rounded-lg border border-default bg-base px-2.5 py-2 text-xs text-primary focus:border-focus focus:outline-none resize-none"
                />
                <div className="flex items-center justify-between gap-2">
                    <span className="text-[10px] text-muted">
                        {t('agent.shortcutHint', {defaultValue: 'Ctrl+Enter to send'})}
                    </span>
                    <button
                        type="button"
                        disabled={isRunning || !draft.trim()}
                        onClick={handleSend}
                        className="inline-flex items-center gap-1.5 rounded-lg bg-accent-primary px-3 py-1.5 text-xs font-medium text-on-accent hover:opacity-90 disabled:opacity-50"
                    >
                        <Send size={12} />
                        {t('agent.send', {defaultValue: 'Send'})}
                    </button>
                </div>
            </div>
        </div>
    );
}
