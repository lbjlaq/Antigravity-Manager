import React, { useState } from 'react';
import { Plus, X, RotateCcw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { usePresetTags } from '../../hooks/usePresetTags';

interface PresetTagsSectionProps {
    currentTags: string[];
    onSelectPreset: (preset: string) => void;
    accentColor?: 'blue' | 'indigo';
}

export const PresetTagsSection: React.FC<PresetTagsSectionProps> = ({
    currentTags,
    onSelectPreset,
    accentColor = 'blue',
}) => {
    const { t } = useTranslation();
    const { presetTags, addPresetTag, removePresetTag, resetPresetTags } = usePresetTags();
    const [isManaging, setIsManaging] = useState(false);
    const [newPresetInput, setNewPresetInput] = useState('');
    const [presetError, setPresetError] = useState('');

    const handleAddPreset = () => {
        const res = addPresetTag(newPresetInput);
        if (!res.ok) {
            if (res.error === 'too_long') {
                setPresetError(t('accounts.tag_editor.error_too_long', '标签长度不能超过 15 个字符'));
            } else if (res.error === 'duplicate') {
                setPresetError(t('accounts.tag_editor.error_duplicate', '该标签已存在'));
            }
            return;
        }
        setNewPresetInput('');
        setPresetError('');
    };

    const pillActiveClass =
        accentColor === 'indigo'
            ? 'bg-indigo-50 dark:bg-indigo-900/20 text-indigo-600 dark:text-indigo-400 hover:bg-indigo-100 dark:hover:bg-indigo-900/40 border border-indigo-200 dark:border-indigo-800/50'
            : 'bg-blue-50 dark:bg-blue-900/20 text-blue-600 dark:text-blue-400 hover:bg-blue-100 dark:hover:bg-blue-900/40 border border-blue-200 dark:border-blue-800/50';

    return (
        <div className="space-y-2">
            <div className="flex items-center justify-between">
                <span className="text-xs font-semibold text-gray-500 dark:text-gray-400 uppercase tracking-wider">
                    {t('accounts.tag_editor.preset_title', '常用快捷标签')}
                </span>
                <div className="flex items-center gap-2">
                    {isManaging && (
                        <button
                            type="button"
                            onClick={() => {
                                resetPresetTags();
                                setPresetError('');
                            }}
                            className="inline-flex items-center gap-1 text-xs text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
                            title={t('accounts.tag_editor.preset_reset', '恢复默认')}
                        >
                            <RotateCcw className="w-3 h-3" />
                            {t('accounts.tag_editor.preset_reset', '恢复默认')}
                        </button>
                    )}
                    <button
                        type="button"
                        onClick={() => {
                            setIsManaging((prev) => !prev);
                            setPresetError('');
                        }}
                        className="text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline"
                    >
                        {isManaging
                            ? t('accounts.tag_editor.preset_done', '完成')
                            : t('accounts.tag_editor.preset_manage', '管理')}
                    </button>
                </div>
            </div>

            <div className="flex flex-wrap gap-1.5 items-center">
                {presetTags.map((preset) => {
                    const exists = currentTags.some((tag) => tag.toLowerCase() === preset.toLowerCase());
                    if (isManaging) {
                        return (
                            <span
                                key={preset}
                                className="inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-lg bg-gray-100 dark:bg-base-200 text-gray-700 dark:text-gray-300 border border-gray-200 dark:border-base-300"
                            >
                                {preset}
                                <button
                                    type="button"
                                    onClick={() => removePresetTag(preset)}
                                    className="text-gray-400 hover:text-red-500 transition-colors"
                                    aria-label={`Remove ${preset}`}
                                >
                                    <X className="w-3 h-3" />
                                </button>
                            </span>
                        );
                    }
                    return (
                        <button
                            key={preset}
                            type="button"
                            onClick={() => onSelectPreset(preset)}
                            disabled={exists}
                            className={`px-2.5 py-1 text-xs font-medium rounded-lg transition-all ${
                                exists
                                    ? 'bg-gray-100 dark:bg-base-200 text-gray-400 dark:text-gray-500 cursor-not-allowed'
                                    : pillActiveClass
                            }`}
                        >
                            {preset} {exists && '✓'}
                        </button>
                    );
                })}

                {isManaging && (
                    <div className="inline-flex items-center gap-1">
                        <input
                            type="text"
                            value={newPresetInput}
                            onChange={(e) => {
                                setNewPresetInput(e.target.value);
                                if (presetError) setPresetError('');
                            }}
                            onKeyDown={(e) => {
                                if (e.key === 'Enter') {
                                    e.preventDefault();
                                    handleAddPreset();
                                }
                            }}
                            placeholder={t('accounts.tag_editor.preset_add_placeholder', '新增快捷标签...')}
                            maxLength={15}
                            className="input input-xs input-bordered w-28 text-xs bg-white dark:bg-base-200"
                        />
                        <button
                            type="button"
                            onClick={handleAddPreset}
                            className="btn btn-xs btn-ghost border border-gray-200 dark:border-base-300 px-1.5"
                            title={t('accounts.tag_editor.add_btn', '添加')}
                        >
                            <Plus className="w-3.5 h-3.5" />
                        </button>
                    </div>
                )}
            </div>

            {isManaging && presetError && (
                <p className="text-xs text-red-500 font-medium">{presetError}</p>
            )}
        </div>
    );
};
