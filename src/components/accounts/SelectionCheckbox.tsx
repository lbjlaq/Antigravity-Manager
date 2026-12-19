import { useEffect, useRef } from 'react';
import { Check, Minus } from 'lucide-react';
import { cn } from '../../utils/cn';

interface SelectionCheckboxProps {
    checked: boolean;
    indeterminate?: boolean;
    disabled?: boolean;
    onChange: () => void;
    ariaLabel: string;
    className?: string;
}

export default function SelectionCheckbox({
    checked,
    indeterminate = false,
    disabled = false,
    onChange,
    ariaLabel,
    className,
}: SelectionCheckboxProps) {
    const inputRef = useRef<HTMLInputElement>(null);
    const isIndeterminate = Boolean(indeterminate && !checked);

    useEffect(() => {
        if (inputRef.current) {
            inputRef.current.indeterminate = isIndeterminate;
        }
    }, [isIndeterminate]);

    return (
        <label
            onClick={(e) => e.stopPropagation()}
            className={cn(
                'relative inline-flex items-center justify-center w-7 h-7 rounded-md transition-colors select-none',
                disabled
                    ? 'opacity-50 cursor-not-allowed'
                    : 'cursor-pointer hover:bg-gray-100/80 dark:hover:bg-white/5',
                className
            )}
        >
            <input
                ref={inputRef}
                type="checkbox"
                checked={checked}
                disabled={disabled}
                onChange={onChange}
                onClick={(e) => e.stopPropagation()}
                aria-label={ariaLabel}
                className="peer absolute inset-0 m-0 h-full w-full cursor-pointer opacity-0 disabled:cursor-not-allowed"
            />
            <span
                aria-hidden="true"
                className={cn(
                    'w-4 h-4 rounded-[5px] border flex items-center justify-center transition-all',
                    'peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500/60 peer-focus-visible:ring-offset-1 dark:peer-focus-visible:ring-offset-base-100',
                    checked || isIndeterminate
                        ? 'border-blue-600 bg-blue-600 text-white dark:border-blue-500 dark:bg-blue-500 shadow-2xs'
                        : 'border-gray-300 dark:border-gray-600 bg-white dark:bg-base-200/70 peer-hover:border-blue-500 dark:peer-hover:border-blue-400'
                )}
            >
                {checked ? (
                    <Check className="w-3 h-3" strokeWidth={2.75} aria-hidden="true" />
                ) : isIndeterminate ? (
                    <Minus className="w-3 h-3" strokeWidth={2.75} aria-hidden="true" />
                ) : null}
            </span>
        </label>
    );
}
