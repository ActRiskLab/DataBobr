import {useCallback, useEffect, useRef, useState} from 'react';
import type {SharedCanvasState} from '@/api/contract';
import {useTabularisClient} from '@/hooks/useTabularisClient';

interface ActiveEditorCanvasInput {
    connectionId: string | null;
    connectionName: string | null;
    database: string | null;
    title: string | null;
    sql: string | null;
    enabled: boolean;
}

export function useSharedCanvas({
    connectionId,
    connectionName,
    database,
    title,
    sql,
    enabled,
}: ActiveEditorCanvasInput) {
    const client = useTabularisClient();
    const [incomingCanvas, setIncomingCanvas] = useState<SharedCanvasState | null>(null);
    const lastSentKeyRef = useRef<string>('');

    useEffect(() => {
        let disposed = false;
        let unsubscribe: (() => void) | undefined;

        void client
            .subscribe('databobr://shared-canvas-updated', (payload) => {
                if (payload.source === 'mcp' && payload.sql.trim().length > 0) {
                    setIncomingCanvas(payload);
                }
            })
            .then((stop) => {
                if (disposed) stop();
                else unsubscribe = stop;
            })
            .catch(() => {});

        return () => {
            disposed = true;
            unsubscribe?.();
        };
    }, [client]);

    useEffect(() => {
        if (!enabled || sql === null) return;
        const key = `${connectionId ?? ''}|${database ?? ''}|${title ?? ''}|${sql}`;
        if (key === lastSentKeyRef.current) return;

        const timer = window.setTimeout(() => {
            lastSentKeyRef.current = key;
            void client
                .call('update_shared_canvas_state', {
                    request: {
                        connectionId,
                        connectionName,
                        database,
                        title,
                        sql,
                        source: 'gui',
                    },
                })
                .catch(() => {});
        }, 400);

        return () => window.clearTimeout(timer);
    }, [client, connectionId, connectionName, database, enabled, sql, title]);

    const dismissIncoming = useCallback(() => {
        setIncomingCanvas(null);
    }, []);

    return {incomingCanvas, dismissIncoming};
}
