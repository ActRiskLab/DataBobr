import {useId, useState} from 'react';
import {useTranslation} from 'react-i18next';
import {HelpCircle, Send} from 'lucide-react';
import clsx from 'clsx';
import type {AgentPendingQuestion} from '@/api/contract';

interface AgentQuestionCardProps {
    question: AgentPendingQuestion;
    disabled?: boolean;
    onSubmit: (
        questionId: string,
        answers: Record<string, string>,
        freeText?: string,
    ) => Promise<void> | void;
}

export function AgentQuestionCard({question, disabled, onSubmit}: AgentQuestionCardProps) {
    const {t} = useTranslation();
    const [selected, setSelected] = useState<Record<string, string>>({});
    const [freeText, setFreeText] = useState('');
    const freeTextId = useId();

    const handleSelect = (qId: string, value: string) => {
        setSelected((prev) => ({...prev, [qId]: value}));
    };

    const handleSubmit = () => {
        void onSubmit(question.questionId, selected, freeText);
    };

    return (
        <div className="rounded-lg border border-default bg-surface p-3 space-y-3 text-xs">
            <div className="flex items-start gap-2">
                <HelpCircle size={15} className="text-accent shrink-0 mt-0.5" />
                <div className="min-w-0 flex-1 space-y-1">
                    <div className="font-semibold text-primary">{question.summary}</div>
                    {question.hypothesis && (
                        <div className="rounded border border-default bg-base px-2.5 py-1.5 text-[11px] text-secondary">
                            <span className="font-medium text-primary">
                                {t('agent.hypothesisLabel', {defaultValue: 'Hypothesis: '})}
                            </span>
                            {question.hypothesis}
                        </div>
                    )}
                </div>
            </div>

            {question.questions.map((item) => (
                <div key={item.id} className="space-y-1.5">
                    <div className="font-medium text-primary">{item.prompt}</div>
                    {item.options.length > 0 && (
                        <div className="flex flex-wrap gap-1.5">
                            {item.options.map((opt) => {
                                const active = selected[item.id] === opt.value;
                                return (
                                    <button
                                        key={opt.value}
                                        type="button"
                                        disabled={disabled}
                                        onClick={() => handleSelect(item.id, opt.value)}
                                        className={clsx(
                                            'rounded-lg border px-2.5 py-1 text-left text-[11px] transition-colors',
                                            active
                                                ? 'border-focus bg-accent-primary text-on-accent font-medium'
                                                : 'border-default bg-base text-secondary hover:text-primary hover:bg-surface-secondary',
                                        )}
                                        title={opt.description}
                                    >
                                        {opt.label}
                                    </button>
                                );
                            })}
                        </div>
                    )}
                </div>
            ))}

            <div className="space-y-1">
                <label htmlFor={freeTextId} className="block text-[11px] text-muted">
                    {t('agent.additionalClarification', {
                        defaultValue: 'Additional clarification / custom answer',
                    })}
                </label>
                <textarea
                    id={freeTextId}
                    rows={2}
                    value={freeText}
                    disabled={disabled}
                    onChange={(e) => setFreeText(e.target.value)}
                    placeholder={t('agent.answerPlaceholder', {
                        defaultValue: 'Specify business rules, date range, or critical fields...',
                    })}
                    className="w-full rounded-lg border border-default bg-base px-2.5 py-1.5 text-xs text-primary focus:border-focus focus:outline-none resize-none"
                />
            </div>

            <div className="flex justify-end">
                <button
                    type="button"
                    disabled={
                        disabled || (Object.keys(selected).length === 0 && !freeText.trim())
                    }
                    onClick={handleSubmit}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-accent-primary px-3 py-1.5 text-xs font-medium text-on-accent hover:opacity-90 disabled:opacity-50"
                >
                    <Send size={12} />
                    {t('agent.submitAnswer', {defaultValue: 'Answer & Continue'})}
                </button>
            </div>
        </div>
    );
}
