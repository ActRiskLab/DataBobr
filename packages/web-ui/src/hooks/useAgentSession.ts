import {useCallback, useEffect, useRef, useState} from 'react';
import {useTabularisClient} from '@/hooks/useTabularisClient';
import type {
    AgentPhase,
    AgentSession,
    AgentSessionSummary,
    AgentStreamEvent,
    AgentToolStep,
} from '@/api/contract';

interface UseAgentSessionOptions {
    connectionId: string | null;
    connectionName: string | null;
    database: string | null;
    schema: string | null;
}

export function useAgentSession({
    connectionId,
    connectionName,
    database,
    schema,
}: UseAgentSessionOptions) {
    const client = useTabularisClient();
    const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
    const [activeSession, setActiveSession] = useState<AgentSession | null>(null);
    const [liveSteps, setLiveSteps] = useState<AgentToolStep[]>([]);
    const [livePhase, setLivePhase] = useState<AgentPhase>('idle');
    const [isRunning, setIsRunning] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const activeSessionIdRef = useRef<string | null>(null);

    useEffect(() => {
        activeSessionIdRef.current = activeSession?.id ?? null;
    }, [activeSession?.id]);

    const refreshSessions = useCallback(async () => {
        try {
            const list = await client.call('agent_list_sessions', {
                connectionId: connectionId ?? null,
            });
            setSessions(list);
            return list;
        } catch (err) {
            setError(String(err));
            return [];
        }
    }, [client, connectionId]);

    const createSession = useCallback(async () => {
        setError(null);
        const created = await client.call('agent_create_session', {
            connectionId,
            connectionName,
            database,
            schema,
        });
        activeSessionIdRef.current = created.id;
        setActiveSession(created);
        setLiveSteps([]);
        setLivePhase(created.phase);
        await refreshSessions();
        return created;
    }, [client, connectionId, connectionName, database, schema, refreshSessions]);

    const selectSession = useCallback(
        async (sessionId: string) => {
            setError(null);
            try {
                const loaded = await client.call('agent_get_session', {sessionId});
                setActiveSession(loaded);
                setLiveSteps([]);
                setLivePhase(loaded.phase);
            } catch (err) {
                setError(String(err));
            }
        },
        [client],
    );

    const deleteSession = useCallback(
        async (sessionId: string) => {
            await client.call('agent_delete_session', {sessionId});
            const list = await refreshSessions();
            if (activeSessionIdRef.current === sessionId) {
                if (list.length > 0) {
                    await selectSession(list[0].id);
                } else {
                    setActiveSession(null);
                }
            }
        },
        [client, refreshSessions, selectSession],
    );

    useEffect(() => {
        let cancelled = false;
        void (async () => {
            const list = await refreshSessions();
            if (cancelled) return;
            if (!activeSessionIdRef.current && list.length > 0) {
                await selectSession(list[0].id);
            }
        })();
        return () => {
            cancelled = true;
        };
    }, [refreshSessions, selectSession]);

    useEffect(() => {
        let unlisten: (() => void) | undefined;
        let disposed = false;

        void client
            .subscribe('databobr://agent-event', (event: AgentStreamEvent) => {
                if (event.sessionId !== activeSessionIdRef.current) return;
                setLivePhase(event.phase);
                if (event.step) {
                    setLiveSteps((prev) => [...prev, event.step!]);
                }
                if (event.sizing || event.dqReport || event.sqlProposal || event.pendingQuestion) {
                    setActiveSession((prev) => {
                        if (!prev || prev.id !== event.sessionId) return prev;
                        let nextProposals = prev.sqlProposals ?? [];
                        if (event.sqlProposal) {
                            const incoming = event.sqlProposal;
                            const idx = nextProposals.findIndex((p) =>
                                incoming.targetKind === 'linked_file'
                                    ? p.targetKind === 'linked_file' &&
                                      p.folderId === incoming.folderId &&
                                      p.relativePath === incoming.relativePath
                                    : p.targetKind === incoming.targetKind &&
                                      p.title === incoming.title,
                            );
                            nextProposals =
                                idx >= 0
                                    ? nextProposals.map((p, i) => (i === idx ? incoming : p))
                                    : [...nextProposals, incoming].slice(-8);
                        }
                        return {
                            ...prev,
                            phase: event.phase,
                            latestSizing: event.sizing ?? prev.latestSizing,
                            latestDqReport: event.dqReport ?? prev.latestDqReport,
                            latestSqlProposal: event.sqlProposal ?? prev.latestSqlProposal,
                            sqlProposals: nextProposals,
                            pendingQuestion: event.pendingQuestion ?? prev.pendingQuestion,
                        };
                    });
                }
            })
            .then((fn) => {
                if (disposed) {
                    fn();
                } else {
                    unlisten = fn;
                }
            })
            .catch(() => {
                // Ignore subscription errors when transport isn't active in unit tests
            });

        return () => {
            disposed = true;
            unlisten?.();
        };
    }, [client]);

    const sendMessage = useCallback(
        async (content: string) => {
            const trimmed = content.trim();
            if (!trimmed || isRunning) return;
            setError(null);
            setIsRunning(true);
            setLiveSteps([]);
            setLivePhase('discovering');
            try {
                let target = activeSession;
                if (!target) {
                    target = await createSession();
                }
                activeSessionIdRef.current = target.id;
                const optimisticMsg = {
                    id: `optimistic-${Date.now()}`,
                    role: 'user' as const,
                    content: trimmed,
                    createdAt: new Date().toISOString(),
                    steps: [],
                };
                setActiveSession((prev) => {
                    const base = prev && prev.id === target.id ? prev : target;
                    return {
                        ...base,
                        phase: 'discovering',
                        pendingQuestion: undefined,
                        sqlProposals: [],
                        messages: [...base.messages, optimisticMsg],
                    };
                });
                const updated = await client.call('agent_send_message', {
                    sessionId: target.id,
                    content: trimmed,
                    connectionId,
                    connectionName,
                    database,
                    schema,
                });
                setActiveSession(updated);
                setLivePhase(updated.phase);
                setLiveSteps([]);
                await refreshSessions();
            } catch (err) {
                setError(String(err));
                setLivePhase('error');
                if (activeSessionIdRef.current) {
                    try {
                        const reloaded = await client.call('agent_get_session', {
                            sessionId: activeSessionIdRef.current,
                        });
                        setActiveSession(reloaded);
                    } catch {
                        // Keep optimistic state if reload fails
                    }
                }
            } finally {
                setIsRunning(false);
            }
        },
        [
            activeSession,
            client,
            connectionId,
            connectionName,
            createSession,
            database,
            isRunning,
            refreshSessions,
            schema,
        ],
    );

    const answerQuestion = useCallback(
        async (questionId: string, answers: Record<string, string>, freeText?: string) => {
            if (!activeSession || isRunning) return;
            setError(null);
            setIsRunning(true);
            setLiveSteps([]);
            setLivePhase('probing');
            try {
                const updated = await client.call('agent_answer_question', {
                    sessionId: activeSession.id,
                    questionId,
                    answers,
                    freeText: freeText?.trim() || null,
                });
                setActiveSession(updated);
                setLivePhase(updated.phase);
                setLiveSteps([]);
                await refreshSessions();
            } catch (err) {
                setError(String(err));
                setLivePhase('error');
            } finally {
                setIsRunning(false);
            }
        },
        [activeSession, client, isRunning, refreshSessions],
    );

    const cancelRun = useCallback(async () => {
        if (!activeSession) return;
        try {
            await client.call('agent_cancel_run', {sessionId: activeSession.id});
            setLivePhase('cancelled');
        } catch {
            // Best effort
        }
    }, [activeSession, client]);

    const setRawDataMode = useCallback(
        async (enabled: boolean) => {
            let target = activeSession;
            if (!target) {
                target = await createSession();
            }
            try {
                const updated = await client.call('agent_set_raw_data_mode', {
                    sessionId: target.id,
                    enabled,
                });
                setActiveSession(updated);
            } catch (err) {
                setError(String(err));
            }
        },
        [activeSession, client, createSession],
    );

    const applyScriptDiff = useCallback(
        async (
            folderId: string,
            relativePath: string,
            expectedVersion: string,
            updatedContent: string,
        ) => {
            return client.call('agent_apply_script_diff', {
                folderId,
                relativePath,
                expectedVersion,
                updatedContent,
            });
        },
        [client],
    );

    return {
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
    };
}
