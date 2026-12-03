import { useState, useCallback, useEffect } from 'react';
import { createPortal } from 'react-dom';
import Toast, { ToastAction, ToastType } from './Toast';

export interface ToastItem {
    id: string;
    message: string;
    type: ToastType;
    duration?: number;
    action?: ToastAction;
}

export interface ShowToastOptions {
    action?: ToastAction;
}

let toastCounter = 0;
let addToastExternal: ((message: string, type: ToastType, duration?: number, options?: ShowToastOptions) => void) | null = null;

export const showToast = (
    message: string,
    type: ToastType = 'info',
    duration: number = 3000,
    options?: ShowToastOptions
) => {
    if (addToastExternal) {
        addToastExternal(message, type, duration, options);
    } else {
        console.warn('ToastContainer not mounted');
    }
};

const ToastContainer = () => {
    const [toasts, setToasts] = useState<ToastItem[]>([]);

    const addToast = useCallback((message: string, type: ToastType, duration?: number, options?: ShowToastOptions) => {
        const id = `toast-${Date.now()}-${toastCounter++}`;
        setToasts(prev => [...prev, { id, message, type, duration, action: options?.action }]);
    }, []);

    const removeToast = useCallback((id: string) => {
        setToasts(prev => prev.filter(t => t.id !== id));
    }, []);

    useEffect(() => {
        addToastExternal = addToast;
        return () => {
            addToastExternal = null;
        };
    }, [addToast]);

    return createPortal(
        <div className="fixed bottom-16 left-1/2 -translate-x-1/2 z-[200] flex flex-col items-center gap-2.5 pointer-events-none max-w-[calc(100vw-2rem)]">
            <div className="flex flex-col items-center gap-2.5 pointer-events-auto">
                {toasts.map(toast => (
                    <Toast
                        key={toast.id}
                        {...toast}
                        onClose={removeToast}
                    />
                ))}
            </div>
        </div>,
        document.body
    );
};

export default ToastContainer;
