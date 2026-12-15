import {useId} from 'react';
import {useTranslation} from 'react-i18next';
import {Select} from '@/components/ui/Select';
import type {AccessMode} from '@/types/ai';

export const ACCESS_MODE_LABELS = {
    read_only: 'mcp.safety.accessModeReadOnly',
    sandbox_write: 'mcp.safety.accessModeSandboxWrite',
    approve_for_me: 'mcp.safety.accessModeApproveForMe',
    full_access: 'mcp.safety.accessModeFullAccess',
} as const satisfies Record<AccessMode, string>;

export function parseAccessMode(value: unknown): AccessMode | null {
    return value === 'read_only' ||
        value === 'sandbox_write' ||
        value === 'approve_for_me' ||
        value === 'full_access'
        ? value
        : null;
}

export function parseAllowedWriteSchemas(raw: string): string[] {
    const seen = new Set<string>();
    const result: string[] = [];
    for (const part of raw.split(',')) {
        const trimmed = part.trim();
        if (!trimmed) continue;
        const key = trimmed.toLowerCase();
        if (seen.has(key)) continue;
        seen.add(key);
        result.push(trimmed);
    }
    return result;
}

interface AccessModeSelectProps {
    value: AccessMode | null | undefined;
    globalMode: AccessMode | null | undefined;
    allowedWriteSchemas: string[] | undefined;
    readOnly: boolean;
    onChangeMode: (mode: AccessMode | null) => void;
    onChangeAllowedSchemas: (schemas: string[]) => void;
}

export function AccessModeSelect({
    value,
    globalMode,
    allowedWriteSchemas,
    readOnly,
    onChangeMode,
    onChangeAllowedSchemas,
}: AccessModeSelectProps) {
    const {t} = useTranslation();
    const selectId = useId();
    const schemasInputId = useId();
    const hintId = useId();
    const inheritedMode = parseAccessMode(globalMode) ?? 'approve_for_me';
    const effectiveMode = readOnly ? 'read_only' : (parseAccessMode(value) ?? inheritedMode);
    const showSchemasInput =
        !readOnly && (effectiveMode === 'sandbox_write' || effectiveMode === 'approve_for_me');

    return (
        <div className="space-y-3">
            <div className="space-y-1.5">
                <label htmlFor={selectId} className="block text-xs font-medium text-secondary">
                    {t('newConnection.accessMode', {defaultValue: 'AI / MCP access mode'})}
                </label>
                <Select
                    id={selectId}
                    ariaLabel={t('newConnection.accessMode', {
                        defaultValue: 'AI / MCP access mode',
                    })}
                    variant="form"
                    value={value ?? ''}
                    disabled={readOnly}
                    onChange={(next) => onChangeMode(parseAccessMode(next))}
                    ariaDescribedBy={readOnly ? hintId : undefined}
                    options={['', ...Object.keys(ACCESS_MODE_LABELS)]}
                    labels={{
                        '': t('newConnection.accessModeInherit', {
                            defaultValue: 'Inherit global ({{mode}})',
                            mode: t(ACCESS_MODE_LABELS[inheritedMode], {
                                defaultValue: inheritedMode,
                            }),
                        }),
                        ...Object.fromEntries(
                            Object.entries(ACCESS_MODE_LABELS).map(([mode, label]) => [
                                mode,
                                t(label, {defaultValue: mode}),
                            ]),
                        ),
                    }}
                />
                {readOnly && (
                    <p id={hintId} className="text-xs text-muted">
                        {t('newConnection.accessModeReadOnlyHint', {
                            defaultValue:
                                'Read-only connections always enforce read_only mode for AI and MCP.',
                        })}
                    </p>
                )}
            </div>

            {showSchemasInput && (
                <div className="space-y-1.5">
                    <label
                        htmlFor={schemasInputId}
                        className="block text-xs font-medium text-secondary"
                    >
                        {t('newConnection.allowedWriteSchemas', {
                            defaultValue: 'Allowed write schemas (sandbox_*, exact names)',
                        })}
                    </label>
                    <input
                        id={schemasInputId}
                        type="text"
                        value={(allowedWriteSchemas ?? []).join(', ')}
                        onChange={(event) =>
                            onChangeAllowedSchemas(parseAllowedWriteSchemas(event.target.value))
                        }
                        placeholder="sandbox_*, analytics_tmp"
                        className="w-full bg-base border border-default rounded px-3 py-2 text-sm text-primary font-mono focus:outline-none focus:border-focus"
                    />
                    <p className="text-xs text-muted">
                        {t('newConnection.allowedWriteSchemasHint', {
                            defaultValue:
                                'Comma-separated schema names or prefix_* wildcards permitted for autonomous writes in sandbox_write / approve_for_me.',
                        })}
                    </p>
                </div>
            )}
        </div>
    );
}
