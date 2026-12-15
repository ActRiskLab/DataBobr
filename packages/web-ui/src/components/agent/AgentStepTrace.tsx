import {useState} from 'react';
import {useTranslation} from 'react-i18next';
import {
    AlertTriangle,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Code2,
    Database,
    ExternalLink,
    Gauge,
    Search,
    ShieldAlert,
} from 'lucide-react';
import clsx from 'clsx';
import type {AgentToolStep, VolumeAssessment} from '@/api/contract';

interface AgentStepTraceProps {
    steps: AgentToolStep[];
    onOpenSqlInTab: (sql: string, title?: string) => void;
}

function getStepIcon(toolName: string, status: string) {
    if (status === 'error' || status === 'blocked') {
        return <ShieldAlert size={13} className="text-error shrink-0" />;
    }
    if (status === 'warning') {
        return <AlertTriangle size={13} className="text-warning shrink-0" />;
    }
    if (toolName.includes('catalog')) return <Search size={13} className="text-accent shrink-0" />;
    if (toolName.includes('script')) return <Code2 size={13} className="text-accent shrink-0" />;
    if (toolName === 'estimate_volume') return <Gauge size={13} className="text-warning shrink-0" />;
    if (toolName.includes('query') || toolName.includes('profile')) {
        return <Database size={13} className="text-accent shrink-0" />;
    }
    return <CheckCircle2 size={13} className="text-success shrink-0" />;
}

function isVolumePayload(payload: unknown): payload is VolumeAssessment {
    return (
        typeof payload === 'object' &&
        payload !== null &&
        'tier' in payload &&
        typeof (payload as VolumeAssessment).tier === 'string'
    );
}

export function AgentStepTrace({steps, onOpenSqlInTab}: AgentStepTraceProps) {
    const {t} = useTranslation();
    const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});

    if (steps.length === 0) return null;

    const toggle = (id: string) => {
        setExpandedIds((prev) => ({...prev, [id]: !prev[id]}));
    };

    return (
        <div className="mt-2 space-y-1.5">
            {steps.map((step) => {
                const expanded = Boolean(expandedIds[step.id]);
                const sizing = isVolumePayload(step.payload) ? step.payload : null;
                return (
                    <div
                        key={step.id}
                        className="rounded-lg border border-default bg-surface text-xs overflow-hidden"
                    >
                        <button
                            type="button"
                            onClick={() => toggle(step.id)}
                            aria-expanded={expanded}
                            className="w-full flex items-center gap-2 px-2.5 py-1.5 text-left hover:bg-surface-secondary/50 transition-colors"
                        >
                            {expanded ? (
                                <ChevronDown size={12} className="text-muted shrink-0" />
                            ) : (
                                <ChevronRight size={12} className="text-muted shrink-0" />
                            )}
                            {getStepIcon(step.toolName, step.status)}
                            <span className="font-mono text-[11px] text-secondary shrink-0">
                                {step.toolName}
                            </span>
                            <span className="min-w-0 flex-1 truncate text-muted">
                                {step.summary}
                            </span>
                            {sizing && (
                                <span
                                    className={clsx(
                                        'rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase shrink-0',
                                        sizing.tier === 'large'
                                            ? 'bg-surface-secondary text-error'
                                            : sizing.tier === 'medium'
                                              ? 'bg-surface-secondary text-warning'
                                              : 'bg-surface-secondary text-success',
                                    )}
                                >
                                    {sizing.tier}
                                </span>
                            )}
                            <span className="text-[10px] text-muted shrink-0">
                                {step.durationMs}ms
                            </span>
                        </button>

                        {expanded && (
                            <div className="border-t border-default bg-base px-2.5 py-2 space-y-2">
                                {sizing && (
                                    <div className="space-y-1 text-[11px]">
                                        <div className="flex flex-wrap gap-3 text-secondary">
                                            {sizing.estimatedRows !== undefined && (
                                                <span>
                                                    {t('agent.sizing.estRows', {
                                                        defaultValue: 'Est. rows: {{rows}}',
                                                        rows: sizing.estimatedRows.toLocaleString(),
                                                    })}
                                                </span>
                                            )}
                                            {sizing.estimatedCost !== undefined && (
                                                <span>
                                                    {t('agent.sizing.estCost', {
                                                        defaultValue: 'Cost: {{cost}}',
                                                        cost: Math.round(sizing.estimatedCost).toLocaleString(),
                                                    })}
                                                </span>
                                            )}
                                        </div>
                                        {sizing.warnings.map((w, i) => (
                                            <div key={i} className="text-warning">
                                                • {w}
                                            </div>
                                        ))}
                                        {sizing.recommendedScopeHint && (
                                            <div className="text-muted">
                                                {sizing.recommendedScopeHint}
                                            </div>
                                        )}
                                    </div>
                                )}

                                {step.sql && (
                                    <div className="space-y-1.5">
                                        <pre className="overflow-x-auto rounded border border-default bg-elevated p-2 font-mono text-[11px] text-primary whitespace-pre-wrap break-all">
                                            {step.sql}
                                        </pre>
                                        <button
                                            type="button"
                                            onClick={() =>
                                                onOpenSqlInTab(
                                                    step.sql!,
                                                    `Probe: ${step.toolName}`,
                                                )
                                            }
                                            className="inline-flex items-center gap-1 rounded border border-default bg-surface-secondary px-2 py-1 text-[11px] font-medium text-primary hover:bg-surface"
                                        >
                                            <ExternalLink size={11} />
                                            {t('agent.openProbeInTab', {
                                                defaultValue: 'Open SQL in tab',
                                            })}
                                        </button>
                                    </div>
                                )}
                            </div>
                        )}
                    </div>
                );
            })}
        </div>
    );
}
