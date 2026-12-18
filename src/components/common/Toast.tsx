import { useState, useEffect } from 'react';
import { CheckCircle, XCircle, Info, AlertTriangle, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';

export type ToastType = 'success' | 'error' | 'info' | 'warning';

export interface ToastAction {
    label: string;
    onClick: () => void;
}

export interface ToastProps {
    id: string;
    message: string;
    type: ToastType;
    duration?: number;
    action?: ToastAction;
    onClose: (id: string) => void;
}

const Toast = ({ id, message, type, duration = 3000, action, onClose }: ToastProps) => {
    const { t } = useTranslation();
    const [isVisible, setIsVisible] = useState(false);

    const triggerClose = () => {
        setIsVisible(false);
        setTimeout(() => onClose(id), 300);
    };

    useEffect(() => {
        // Exciting entrance
        requestAnimationFrame(() => setIsVisible(true));

        if (duration > 0) {
            const timer = setTimeout(() => {
                setIsVisible(false);
                setTimeout(() => onClose(id), 300); // Wait for transition
            }, duration);
            return () => clearTimeout(timer);
        }
    }, [duration, id, onClose]);

    const getIcon = () => {
        switch (type) {
            case 'success': return <CheckCircle className="w-5 h-5 text-green-500 shrink-0" aria-hidden="true" />;
            case 'error': return <XCircle className="w-5 h-5 text-red-500 shrink-0" aria-hidden="true" />;
            case 'warning': return <AlertTriangle className="w-5 h-5 text-yellow-500 shrink-0" aria-hidden="true" />;
            case 'info': default: return <Info className="w-5 h-5 text-blue-500 shrink-0" aria-hidden="true" />;
        }
    };

    const getStyles = () => {
        switch (type) {
            case 'success': return 'border-green-100 dark:border-green-900/30 bg-white dark:bg-base-100';
            case 'error': return 'border-red-100 dark:border-red-900/30 bg-white dark:bg-base-100';
            case 'warning': return 'border-yellow-100 dark:border-yellow-900/30 bg-white dark:bg-base-100';
            case 'info': default: return 'border-blue-100 dark:border-blue-900/30 bg-white dark:bg-base-100';
        }
    };

    return (
        <div
            role={type === 'error' ? 'alert' : 'status'}
            className={`flex items-center gap-3 px-4 py-2.5 rounded-xl shadow-lg border transition-all duration-300 transform max-w-[min(92vw,680px)] ${getStyles()} ${isVisible ? 'opacity-100 translate-y-0' : 'opacity-0 translate-y-2'}`}
            style={{ minWidth: '300px' }}
        >
            {getIcon()}
            <p className="flex-1 text-sm font-medium text-gray-700 dark:text-base-content">{message}</p>
            {action && (
                <button
                    type="button"
                    onClick={() => {
                        action.onClick();
                        triggerClose();
                    }}
                    className="shrink-0 whitespace-nowrap px-2.5 py-1 rounded-md text-xs font-medium text-gray-600 dark:text-gray-300 bg-gray-100 hover:bg-gray-200 dark:bg-white/10 dark:hover:bg-white/15 hover:text-gray-900 dark:hover:text-white transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                >
                    {action.label}
                </button>
            )}
            <button
                type="button"
                aria-label={t('common.close', 'Close')}
                onClick={triggerClose}
                className="text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-200 transition-colors rounded p-0.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
            >
                <X className="w-4 h-4" aria-hidden="true" />
            </button>
        </div>
    );
};

export default Toast;
