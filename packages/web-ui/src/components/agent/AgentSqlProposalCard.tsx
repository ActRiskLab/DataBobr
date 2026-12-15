import {useState} from 'react';
import {useTranslation} from 'react-i18next';
import {Check, Code2, ExternalLink, FileDiff} from 'lucide-react';
import type {SqlProposal} from '@/api/contract';

interface AgentSqlProposalCardProps {
    proposal: SqlProposal;
    onApplyToEditor: (sql: string, title?: string) => void;
    onOpenInNewTab: (sql: string, title?: string) => void;
    onApplyFileDiff?: (proposal: SqlProposal) => Promise<void>;
}

export function AgentSqlProposalCard({
    proposal,
    onApplyToEditor,
    onOpenInNewTab,
    onApplyFileDiff,
}: AgentSqlProposalCardProps) {
    const {t} = useTranslation();
    const [applying, setApplying] = useState(false);
    const [applied, setApplied] = useState(false);

    const isFileDiff = proposal.targetKind === 'linked_file' && Boolean(proposal.relativePath);

    const handleApplyFile = async () => {
        if (!onApplyFileDiff) return;
        setApplying(true);
        try {
            await onApplyFileDiff(proposal);
            setApplied(true);
        } finally {
            setApplying(false);
        }
    };

    return (
        <div className="rounded-lg border border-default bg-surface p-3 space-y-2 text-xs">
            <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 font-semibold text-primary min-w-0">
                    {isFileDiff ? (
                        <FileDiff size={14} className="text-accent shrink-0" />
                    ) : (
                        <Code2 size={14} className="text-accent shrink-0" />
                    )}
                    <span className="truncate">{proposal.title}</span>
                </div>
                {proposal.relativePath && (
                    <span className="font-mono text-[10px] text-muted truncate">
                        {proposal.relativePath}
                    </span>
                )}
            </div>

            <pre className="max-h-48 overflow-auto rounded border border-default bg-base p-2 font-mono text-[11px] text-primary whitespace-pre-wrap break-all">
                {proposal.sql}
            </pre>

            <div className="flex flex-wrap items-center gap-2">
                {!isFileDiff ? (
                    <>
                        <button
                            type="button"
                            onClick={() => onApplyToEditor(proposal.sql, proposal.title)}
                            className="inline-flex items-center gap-1 rounded-lg bg-accent-primary px-2.5 py-1 text-[11px] font-medium text-on-accent hover:opacity-90"
                        >
                            <Check size={12} />
                            {t('agent.applyToEditor', {defaultValue: 'Insert into Editor'})}
                        </button>
                        <button
                            type="button"
                            onClick={() => onOpenInNewTab(proposal.sql, proposal.title)}
                            className="inline-flex items-center gap-1 rounded-lg border border-default bg-surface-secondary px-2.5 py-1 text-[11px] font-medium text-primary hover:bg-surface"
                        >
                            <ExternalLink size={12} />
                            {t('agent.openNewTab', {defaultValue: 'Open in New Tab'})}
                        </button>
                    </>
                ) : (
                    <button
                        type="button"
                        disabled={applying || applied || !onApplyFileDiff}
                        onClick={() => void handleApplyFile()}
                        className="inline-flex items-center gap-1 rounded-lg bg-accent-primary px-2.5 py-1 text-[11px] font-medium text-on-accent hover:opacity-90 disabled:opacity-50"
                    >
                        <Check size={12} />
                        {applied
                            ? t('agent.fileApplied', {defaultValue: 'Applied to file'})
                            : applying
                              ? t('agent.applyingFile', {defaultValue: 'Applying...'})
                              : t('agent.applyFileDiff', {defaultValue: 'Apply to Script File'})}
                    </button>
                )}
            </div>
        </div>
    );
}
