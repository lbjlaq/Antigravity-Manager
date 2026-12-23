import { useState, useCallback, useEffect, useRef } from 'react';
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
    const containerRef = useRef<HTMLDivElement>(null);
    const latestToastId = toasts[toasts.length - 1]?.id;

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

    useEffect(() => {
        const el = containerRef.current as (HTMLDivElement & {
            showPopover?: () => void;
            hidePopover?: () => void;
        }) | null;
        if (!el || typeof el.showPopover !== 'function' || toasts.length === 0) {
            return;
        }
        // Re-promote the manual popover so it stays in the top layer above any modal <dialog>.
        try {
            if (el.matches(':popover-open')) {
                el.hidePopover?.();
            }
            el.showPopover();
        } catch {
            // Fall back to fixed z-[200] stacking if the Popover API is rejected.
        }
    }, [latestToastId, toasts.length]);

    if (toasts.length === 0) {
        return null;
    }

    return createPortal(
        <div
            ref={containerRef}
            popover="manual"
            className="fixed top-auto bottom-16 left-1/2 right-auto -translate-x-1/2 m-0 p-0 border-0 bg-transparent overflow-visible z-[200] pointer-events-none max-w-[calc(100vw-2rem)] w-max"
        >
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
