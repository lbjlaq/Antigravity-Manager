import { useState, useCallback } from 'react';

export const DEFAULT_PRESET_TAGS = ['主力', '备用', '高配', '测试', 'Claude', 'Gemini'];
const STORAGE_KEY = 'antigravity_preset_tags';
const MAX_TAG_LENGTH = 15;

function loadPresetTags(): string[] {
    try {
        const raw = localStorage.getItem(STORAGE_KEY);
        if (!raw) return DEFAULT_PRESET_TAGS;
        const parsed = JSON.parse(raw);
        if (Array.isArray(parsed) && parsed.every((item) => typeof item === 'string')) {
            return parsed;
        }
    } catch {
        // Fallback to defaults if storage is corrupted or unavailable
    }
    return DEFAULT_PRESET_TAGS;
}

function savePresetTags(tags: string[]): void {
    try {
        localStorage.setItem(STORAGE_KEY, JSON.stringify(tags));
    } catch {
        // Ignore storage quota/access errors
    }
}

export function usePresetTags() {
    const [presetTags, setPresetTags] = useState<string[]>(loadPresetTags);

    const addPresetTag = useCallback((rawTag: string): { ok: boolean; error?: 'empty' | 'too_long' | 'duplicate' } => {
        const trimmed = rawTag.trim();
        if (!trimmed) return { ok: false, error: 'empty' };
        if (trimmed.length > MAX_TAG_LENGTH) return { ok: false, error: 'too_long' };

        let added = false;
        let duplicate = false;
        setPresetTags((prev) => {
            if (prev.some((t) => t.toLowerCase() === trimmed.toLowerCase())) {
                duplicate = true;
                return prev;
            }
            const next = [...prev, trimmed];
            savePresetTags(next);
            added = true;
            return next;
        });

        if (duplicate) return { ok: false, error: 'duplicate' };
        return { ok: added };
    }, []);

    const removePresetTag = useCallback((tagToRemove: string) => {
        setPresetTags((prev) => {
            const next = prev.filter((t) => t !== tagToRemove);
            savePresetTags(next);
            return next;
        });
    }, []);

    const resetPresetTags = useCallback(() => {
        savePresetTags(DEFAULT_PRESET_TAGS);
        setPresetTags(DEFAULT_PRESET_TAGS);
    }, []);

    return {
        presetTags,
        addPresetTag,
        removePresetTag,
        resetPresetTags,
    };
}
