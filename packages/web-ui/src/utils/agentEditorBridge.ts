export interface AgentOpenSqlRequest {
    sql: string;
    title?: string;
    mode: 'apply' | 'new-tab';
    connectionId?: string | null;
    database?: string | null;
}

const EVENT_NAME = 'databobr:agent-open-sql';

export function dispatchAgentOpenSql(request: AgentOpenSqlRequest): void {
    window.dispatchEvent(new CustomEvent<AgentOpenSqlRequest>(EVENT_NAME, {detail: request}));
}

export function subscribeAgentOpenSql(
    handler: (request: AgentOpenSqlRequest) => void,
): () => void {
    const listener = (event: Event) => {
        const custom = event as CustomEvent<AgentOpenSqlRequest>;
        if (custom.detail?.sql) {
            handler(custom.detail);
        }
    };
    window.addEventListener(EVENT_NAME, listener);
    return () => window.removeEventListener(EVENT_NAME, listener);
}
