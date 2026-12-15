import {useTranslation} from 'react-i18next';
import {AlertTriangle, BarChart3, CheckCircle2, Sparkles} from 'lucide-react';
import clsx from 'clsx';
import type {DqReport} from '@/api/contract';

interface AgentDqReportCardProps {
    report: DqReport;
    onDiscussIdea: (prompt: string) => void;
}

export function AgentDqReportCard({report, onDiscussIdea}: AgentDqReportCardProps) {
    const {t} = useTranslation();

    return (
        <div className="rounded-lg border border-default bg-surface p-3 space-y-2.5 text-xs">
            <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 font-semibold text-primary">
                    <BarChart3 size={14} className="text-accent shrink-0" />
                    <span className="truncate">
                        {t('agent.dq.title', {
                            defaultValue: 'DQ Audit: {{target}}',
                            target: report.targetLabel,
                        })}
                    </span>
                </div>
                <span className="rounded bg-surface-secondary px-2 py-0.5 font-mono text-[11px] text-secondary">
                    {report.rowCount.toLocaleString()} {t('agent.dq.rows', {defaultValue: 'rows'})}
                </span>
            </div>

            {report.sampledScope && (
                <div className="text-[11px] text-muted">{report.sampledScope}</div>
            )}

            <div className="flex flex-wrap gap-2 text-[11px]">
                {report.duplicateKeyGroups !== undefined && (
                    <span
                        className={clsx(
                            'inline-flex items-center gap-1 rounded border border-default px-2 py-0.5',
                            report.duplicateKeyGroups > 0 ? 'text-error' : 'text-success',
                        )}
                    >
                        {report.duplicateKeyGroups > 0 ? (
                            <AlertTriangle size={11} />
                        ) : (
                            <CheckCircle2 size={11} />
                        )}
                        {t('agent.dq.duplicateKeys', {
                            defaultValue: 'Duplicate key groups: {{count}}',
                            count: report.duplicateKeyGroups,
                        })}
                    </span>
                )}
                {report.joinAudit && (
                    <>
                        <span
                            className={clsx(
                                'inline-flex items-center gap-1 rounded border border-default px-2 py-0.5',
                                report.joinAudit.fanOutRatio > 1.05
                                    ? 'text-warning'
                                    : 'text-secondary',
                            )}
                        >
                            {t('agent.dq.joinFanOut', {
                                defaultValue: 'JOIN ratio: {{ratio}}x ({{base}} -> {{result}})',
                                ratio: report.joinAudit.fanOutRatio.toFixed(2),
                                base: report.joinAudit.baseRows.toLocaleString(),
                                result: report.joinAudit.resultRows.toLocaleString(),
                            })}
                        </span>
                        {report.joinAudit.unmatchedPct !== undefined &&
                            report.joinAudit.unmatchedPct > 0 && (
                                <span
                                    className={clsx(
                                        'inline-flex items-center gap-1 rounded border border-default px-2 py-0.5',
                                        report.joinAudit.unmatchedPct >= 2
                                            ? 'text-warning'
                                            : 'text-secondary',
                                    )}
                                >
                                    {t('agent.dq.unmatchedPct', {
                                        defaultValue: 'Unmatched: {{pct}}%',
                                        pct: report.joinAudit.unmatchedPct.toFixed(1),
                                    })}
                                </span>
                            )}
                    </>
                )}
            </div>

            {report.columns.length > 0 && (
                <div className="max-h-48 overflow-auto rounded border border-default bg-base">
                    <table className="w-full border-collapse text-[11px]">
                        <thead>
                            <tr className="border-b border-default bg-elevated text-left text-muted">
                                <th className="px-2 py-1 font-medium">
                                    {t('agent.dq.column', {defaultValue: 'Column'})}
                                </th>
                                <th className="px-2 py-1 font-medium">
                                    {t('agent.dq.completeness', {defaultValue: 'Non-null %'})}
                                </th>
                                <th className="px-2 py-1 font-medium">
                                    {t('agent.dq.distinct', {defaultValue: 'Distinct'})}
                                </th>
                                <th className="px-2 py-1 font-medium">
                                    {t('agent.dq.criticality', {defaultValue: 'Priority'})}
                                </th>
                            </tr>
                        </thead>
                        <tbody>
                            {report.columns.map((col) => (
                                <tr
                                    key={col.column}
                                    className="border-b border-default last:border-b-0"
                                >
                                    <td className="px-2 py-1 font-mono text-primary">
                                        {col.column}
                                    </td>
                                    <td className="px-2 py-1 font-mono text-secondary">
                                        {col.nonNullPct.toFixed(1)}%
                                    </td>
                                    <td className="px-2 py-1 font-mono text-muted">
                                        {col.distinctCount !== undefined
                                            ? col.distinctCount.toLocaleString()
                                            : '—'}
                                    </td>
                                    <td className="px-2 py-1">
                                        <span
                                            className={clsx(
                                                'rounded px-1.5 py-0.5 text-[10px] font-medium uppercase',
                                                col.suggestedCriticality === 'critical'
                                                    ? 'bg-surface-secondary text-error'
                                                    : col.suggestedCriticality === 'review'
                                                      ? 'bg-surface-secondary text-warning'
                                                      : 'bg-surface-secondary text-muted',
                                            )}
                                            title={col.rationale}
                                        >
                                            {col.suggestedCriticality}
                                        </span>
                                    </td>
                                </tr>
                            ))}
                        </tbody>
                    </table>
                </div>
            )}

            {report.criticalityIdeas.length > 0 && (
                <div className="space-y-1.5 pt-1">
                    <div className="flex items-center gap-1 text-[11px] font-medium text-secondary">
                        <Sparkles size={11} className="text-accent" />
                        {t('agent.dq.ideasTitle', {
                            defaultValue: 'Criticality findings to discuss',
                        })}
                    </div>
                    <div className="space-y-1">
                        {report.criticalityIdeas.map((idea, idx) => (
                            <button
                                key={idx}
                                type="button"
                                onClick={() => onDiscussIdea(idea)}
                                className="w-full rounded border border-default bg-base px-2 py-1.5 text-left text-[11px] text-secondary hover:text-primary hover:bg-surface-secondary transition-colors"
                            >
                                {idea}
                            </button>
                        ))}
                    </div>
                </div>
            )}
        </div>
    );
}
