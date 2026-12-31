import React, { useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { cn } from '../../utils/cn';

export interface CollapsibleCardProps {
    title: string;
    icon: React.ReactNode;
    enabled?: boolean;
    onToggle?: (enabled: boolean) => void;
    children: React.ReactNode;
    defaultExpanded?: boolean;
    rightElement?: React.ReactNode;
    allowInteractionWhenDisabled?: boolean;
}

const CollapsibleCard = React.memo(function CollapsibleCard({
    title,
    icon,
    enabled,
    onToggle,
    children,
    defaultExpanded = false,
    rightElement,
    allowInteractionWhenDisabled = false,
}: CollapsibleCardProps) {
    const [isExpanded, setIsExpanded] = useState(defaultExpanded);
    const panelId = useId();
    const { t } = useTranslation();

    return (
        <div className="bg-white dark:bg-base-100 rounded-xl shadow-xs border border-gray-200/80 dark:border-base-200 overflow-hidden transition-all duration-200 hover:shadow-sm">
            <div className="px-5 py-3.5 flex items-center justify-between gap-3 bg-gray-50/70 dark:bg-base-200 hover:bg-gray-100/70 dark:hover:bg-base-300/70 transition-colors">
                <button
                    type="button"
                    aria-expanded={isExpanded}
                    aria-controls={panelId}
                    onClick={() => setIsExpanded(!isExpanded)}
                    className="flex-1 min-w-0 flex items-center gap-3 text-start rounded-lg py-0.5 -mx-1.5 px-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                >
                    <div className="text-gray-500 dark:text-gray-400 shrink-0" aria-hidden="true">
                        {icon}
                    </div>
                    <span className="font-semibold text-sm text-gray-900 dark:text-white truncate">
                        {title}
                    </span>
                    {enabled !== undefined && (
                        <div className={cn('text-xs px-2.5 py-0.5 rounded-full font-medium border shrink-0', enabled ? 'bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-950/50 dark:text-emerald-400 dark:border-emerald-800/60' : 'bg-gray-100 text-gray-600 border-gray-200 dark:bg-base-200 dark:text-gray-400 dark:border-base-300')}>
                            {enabled ? t('common.enabled') : t('common.disabled')}
                        </div>
                    )}
                    <span
                        className={cn('ms-auto p-1 rounded-lg text-gray-500 dark:text-gray-400 transition-transform duration-200 shrink-0', isExpanded ? 'rotate-180' : '')}
                        aria-hidden="true"
                    >
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
                            <path d="m6 9 6 6 6-6" />
                        </svg>
                    </span>
                </button>

                {(rightElement || (enabled !== undefined && onToggle)) && (
                    <div className="flex items-center gap-4 shrink-0">
                        {rightElement}

                        {enabled !== undefined && onToggle && (
                            <div className="flex items-center">
                                <input
                                    type="checkbox"
                                    aria-label={title}
                                    className="toggle toggle-sm bg-gray-200 dark:bg-base-300 border-gray-300 dark:border-base-300 checked:bg-blue-600 checked:border-blue-600 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                                    checked={enabled}
                                    onChange={(e) => onToggle(e.target.checked)}
                                />
                            </div>
                        )}
                    </div>
                )}
            </div>

            <div
                id={panelId}
                className={`transition-all duration-300 ease-in-out border-t border-gray-200/80 dark:border-base-200 ${isExpanded ? 'max-h-[2000px] opacity-100' : 'max-h-0 opacity-0 overflow-hidden'
                    }`}
            >
                <div className="p-5 relative">
                    {/* Overlay when disabled */}
                    {enabled === false && !allowInteractionWhenDisabled && (
                        <div className="absolute inset-0 bg-gray-900/10 dark:bg-black/40 backdrop-blur-[0.5px] z-10 cursor-not-allowed" />
                    )}
                    <div className={enabled === false && !allowInteractionWhenDisabled ? 'opacity-50 pointer-events-none select-none' : ''}>
                        {children}
                    </div>
                </div>
            </div>
        </div>
    );
});

export default CollapsibleCard;
