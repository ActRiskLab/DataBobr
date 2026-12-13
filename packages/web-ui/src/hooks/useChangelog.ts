import {useEffect, useState} from 'react';
import type {ChangelogEntry} from '@/utils/changelog';

interface UseChangelogResult {
    entries: ChangelogEntry[];
    isLoading: boolean;
    error: string | null;
}

export function useChangelog(_enabled = false): UseChangelogResult {
    const [entries] = useState<ChangelogEntry[]>([]);
    const [isLoading] = useState(false);
    const [error] = useState<string | null>(null);

    useEffect(() => {
        // Air-Gap default: never fetch remote GitHub CHANGELOG.md.
    }, []);

    return {entries, isLoading, error};
}
