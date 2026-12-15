import {describe, it, expect, vi, beforeEach} from 'vitest';
import {render, screen, fireEvent, waitFor} from '@testing-library/react';
import {AgentPanel} from '@/components/agent/AgentPanel';
import type {AgentSession} from '@/api/contract';

const mockCall = vi.fn();
const mockSubscribe = vi.fn().mockResolvedValue(() => {});
const mockShowAlert = vi.fn();

vi.mock('react-i18next', () => ({
    useTranslation: () => ({
        t: (key: string, opts?: {defaultValue?: string}) => opts?.defaultValue ?? key,
    }),
}));

vi.mock('@/hooks/useTabularisClient', () => ({
    useTabularisClient: () => ({
        call: mockCall,
        subscribe: mockSubscribe,
    }),
}));

vi.mock('@/hooks/useDatabase', () => ({
    useDatabase: () => ({
        activeConnectionId: 'conn-gp',
        activeConnectionName: 'Greenplum Prod',
        activeDatabaseName: 'analytics',
        activeSchema: 'public',
    }),
}));

vi.mock('@/hooks/useAlert', () => ({
    useAlert: () => ({
        showAlert: mockShowAlert,
    }),
}));

const baseSession: AgentSession = {
    id: 'sess-1',
    title: 'Orders Mart Discovery',
    connectionId: 'conn-gp',
    connectionName: 'Greenplum Prod',
    database: 'analytics',
    schema: 'public',
    rawDataMode: false,
    phase: 'awaiting_user',
    createdAt: '2026-12-15T00:00:00Z',
    updatedAt: '2026-12-15T00:00:00Z',
    messages: [
        {
            id: 'm1',
            role: 'assistant',
            content: 'Found load_orders.py and checked volume.',
            createdAt: '2026-12-15T00:00:01Z',
            steps: [
                {
                    id: 'st-1',
                    toolName: 'estimate_volume',
                    phase: 'sizing',
                    status: 'warning',
                    summary: 'Large table: 15M rows',
                    sql: 'SELECT * FROM analytics.fact_orders',
                    durationMs: 45,
                    payload: {
                        tier: 'large',
                        estimatedRows: 15000000,
                        estimatedCost: 250000,
                        hasFullScanWarning: true,
                        hasMotionWarning: true,
                        hasPartitionFilter: false,
                        hasRowLimit: false,
                        tables: [],
                        warnings: ['Full table scan detected'],
                        recommendedScopeHint: 'Filter by report_dt',
                    },
                },
            ],
        },
    ],
    pendingQuestion: {
        questionId: 'q-scope',
        summary: 'Confirm date window for heavy table',
        hypothesis: 'fact_orders has 15M rows; load_orders.py filters by report_dt',
        questions: [
            {
                id: 'window',
                prompt: 'Which date window should we probe?',
                allowFreeText: true,
                options: [
                    {label: 'Last 7 days', value: '7d'},
                    {label: 'Last 30 days', value: '30d'},
                ],
            },
        ],
    },
    latestDqReport: {
        targetLabel: 'mart.orders_daily',
        rowCount: 1000,
        keyColumns: ['order_id'],
        duplicateKeyGroups: 0,
        columns: [
            {
                column: 'order_id',
                nonNullCount: 1000,
                nullCount: 0,
                nonNullPct: 100,
                distinctCount: 1000,
                catalogTags: ['Tier1'],
                suggestedCriticality: 'critical',
                rationale: 'Key column',
            },
            {
                column: 'client_segment',
                nonNullCount: 820,
                nullCount: 180,
                nonNullPct: 82,
                distinctCount: 5,
                catalogTags: [],
                suggestedCriticality: 'review',
                rationale: 'Partial completeness',
            },
        ],
        joinAudit: {
            baseRows: 1000,
            resultRows: 1000,
            fanOutRatio: 1.0,
            warnings: [],
        },
        criticalityIdeas: ['client_segment has 18% NULL — is this critical?'],
    },
};

describe('AgentPanel', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mockCall.mockImplementation(async (cmd: string, req: unknown) => {
            if (cmd === 'agent_list_sessions') {
                return [
                    {
                        id: baseSession.id,
                        title: baseSession.title,
                        connectionId: baseSession.connectionId,
                        connectionName: baseSession.connectionName,
                        database: baseSession.database,
                        schema: baseSession.schema,
                        rawDataMode: baseSession.rawDataMode,
                        phase: baseSession.phase,
                        createdAt: baseSession.createdAt,
                        updatedAt: baseSession.updatedAt,
                    },
                ];
            }
            if (cmd === 'agent_get_session') {
                return baseSession;
            }
            if (cmd === 'agent_set_raw_data_mode') {
                const payload = req as {enabled: boolean};
                return {...baseSession, rawDataMode: payload.enabled};
            }
            if (cmd === 'agent_answer_question') {
                return {...baseSession, pendingQuestion: undefined, phase: 'completed'};
            }
            return baseSession;
        });
    });

    it('defaults to Aggregates Only and toggles Raw Data mode explicitly', async () => {
        render(<AgentPanel onClose={vi.fn()} isPinned={false} onTogglePin={vi.fn()} />);

        const toggle = await screen.findByRole('switch');
        expect(toggle).toHaveAttribute('aria-checked', 'false');
        expect(screen.getByText('Aggregates only')).toBeInTheDocument();

        fireEvent.click(toggle);

        await waitFor(() => {
            expect(mockCall).toHaveBeenCalledWith('agent_set_raw_data_mode', {
                sessionId: 'sess-1',
                enabled: true,
            });
        });
        expect(await screen.findByText('Raw sample (PII masked)')).toBeInTheDocument();
    });

    it('renders sizing trace, dispatches open SQL event, submits question answer, and shows DQ report', async () => {
        const openHandler = vi.fn();
        window.addEventListener('databobr:agent-open-sql', openHandler);

        render(<AgentPanel onClose={vi.fn()} isPinned={false} onTogglePin={vi.fn()} />);

        // Expand sizing step trace and open probe SQL in tab
        const stepBtn = await screen.findByText('estimate_volume');
        fireEvent.click(stepBtn);
        const openBtn = await screen.findByText('Open SQL in tab');
        fireEvent.click(openBtn);
        expect(openHandler).toHaveBeenCalledTimes(1);

        // DQ report table and criticality idea visible
        expect(screen.getByText('client_segment')).toBeInTheDocument();
        expect(screen.getByText('82.0%')).toBeInTheDocument();
        expect(
            screen.getByText('client_segment has 18% NULL — is this critical?'),
        ).toBeInTheDocument();

        // Answer structured ask_user question
        fireEvent.click(screen.getByText('Last 7 days'));
        fireEvent.click(screen.getByText('Answer & Continue'));

        await waitFor(() => {
            expect(mockCall).toHaveBeenCalledWith('agent_answer_question', {
                sessionId: 'sess-1',
                questionId: 'q-scope',
                answers: {window: '7d'},
                freeText: null,
            });
        });

        window.removeEventListener('databobr:agent-open-sql', openHandler);
    });

    it('renders multiple SQL/diff proposals simultaneously and shows unmatchedPct badge', async () => {
        const multiSession: AgentSession = {
            ...baseSession,
            pendingQuestion: undefined,
            latestDqReport: {
                ...baseSession.latestDqReport!,
                joinAudit: {
                    baseRows: 1000,
                    resultRows: 950,
                    fanOutRatio: 0.95,
                    unmatchedPct: 5.0,
                    warnings: [],
                },
            },
            sqlProposals: [
                {
                    id: 'prop-canvas',
                    title: 'Corrected Mart SQL',
                    sql: 'SELECT 1;',
                    targetKind: 'canvas',
                },
                {
                    id: 'prop-dag',
                    title: 'Fix load_loan_mart.py',
                    sql: 'print("ok")',
                    targetKind: 'linked_file',
                    folderId: 'f1',
                    relativePath: 'dags/load_loan_mart.py',
                    expectedVersion: 'v1',
                    originalContent: 'print("old")',
                    updatedContent: 'print("ok")',
                },
            ],
        };
        mockCall.mockImplementation(async (cmd: string) => {
            if (cmd === 'agent_list_sessions') return [multiSession];
            if (cmd === 'agent_get_session') return multiSession;
            return multiSession;
        });

        render(<AgentPanel onClose={vi.fn()} isPinned={false} onTogglePin={vi.fn()} />);

        expect(await screen.findByText('Corrected Mart SQL')).toBeInTheDocument();
        expect(screen.getByText('Fix load_loan_mart.py')).toBeInTheDocument();
        expect(screen.getByText(/Unmatched:/)).toBeInTheDocument();
    });
});
