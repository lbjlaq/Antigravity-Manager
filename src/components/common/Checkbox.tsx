import React from 'react';
import { Check } from 'lucide-react';
import { cn } from '../../utils/cn';

type CheckboxTone = 'primary' | 'success' | 'error';
type CheckboxSize = 'xs' | 'sm';

const TONE_CLASSES: Record<CheckboxTone, { checked: string; ring: string }> = {
    primary: {
        checked: 'bg-blue-600 border-blue-600 text-white hover:bg-blue-700',
        ring: 'peer-focus-visible:ring-blue-500/40',
    },
    success: {
        checked: 'bg-emerald-600 border-emerald-600 text-white hover:bg-emerald-700',
        ring: 'peer-focus-visible:ring-emerald-500/40',
    },
    error: {
        checked: 'bg-rose-600 border-rose-600 text-white hover:bg-rose-700',
        ring: 'peer-focus-visible:ring-rose-500/40',
    },
};

const SIZE_CLASSES: Record<CheckboxSize, { box: string; icon: number }> = {
    xs: { box: 'w-3.5 h-3.5 rounded-[4px]', icon: 10 },
    sm: { box: 'w-4 h-4 rounded-[5px]', icon: 11 },
};

export interface CheckboxProps {
    checked: boolean;
    onChange: (checked: boolean) => void;
    disabled?: boolean;
    size?: CheckboxSize;
    tone?: CheckboxTone;
    id?: string;
    ariaLabel?: string;
    className?: string;
}

export const Checkbox: React.FC<CheckboxProps> = ({
    checked,
    onChange,
    disabled = false,
    size = 'sm',
    tone = 'primary',
    id,
    ariaLabel,
    className,
}) => {
    const toneStyle = TONE_CLASSES[tone];
    const sizeStyle = SIZE_CLASSES[size];

    return (
        <span className={cn('relative inline-flex items-center justify-center shrink-0 align-middle', sizeStyle.box, className)}>
            <input
                id={id}
                type="checkbox"
                checked={checked}
                disabled={disabled}
                onChange={(e) => onChange(e.target.checked)}
                onClick={(e) => e.stopPropagation()}
                aria-label={ariaLabel}
                className="peer absolute inset-0 w-full h-full opacity-0 m-0 z-10 cursor-pointer disabled:cursor-not-allowed"
            />
            <span
                aria-hidden="true"
                className={cn(
                    'w-full h-full inline-flex items-center justify-center border transition-all duration-150 peer-focus-visible:ring-2 peer-focus-visible:ring-offset-1 pointer-events-none',
                    sizeStyle.box,
                    toneStyle.ring,
                    disabled && 'opacity-50',
                    checked
                        ? toneStyle.checked
                        : 'bg-white dark:bg-base-100 border-gray-300 dark:border-gray-600 peer-hover:border-blue-400 dark:peer-hover:border-blue-500'
                )}
            >
                {checked && <Check size={sizeStyle.icon} strokeWidth={3} />}
            </span>
        </span>
    );
};
