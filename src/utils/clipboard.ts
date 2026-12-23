function getClipboardFallbackContainer(): HTMLElement {
    const active = document.activeElement as HTMLElement | null;
    const activeDialog = active?.closest?.('dialog[open]') as HTMLElement | null;
    if (activeDialog) {
        return activeDialog;
    }

    // When a native modal <dialog> is open via showModal(), everything outside it in
    // document.body is inert, so focus()/select()/execCommand('copy') fail silently.
    const openDialogs = document.querySelectorAll('dialog[open]');
    if (openDialogs.length > 0) {
        return openDialogs[openDialogs.length - 1] as HTMLElement;
    }

    return document.body;
}

/**
 * 健壮的剪贴板复制工具函数
 *
 * 浏览器限制：在非安全上下文（非 HTTPS 或 localhost）下，navigator.clipboard 是 undefined。
 * 本函数通过 execCommand('copy') 提供回退方案，并将临时 textarea 挂到当前激活的
 * modal <dialog> 内，确保在 HTTP 环境（如 Docker 局域网 IP 访问）和弹窗内都能正常工作。
 */
export async function copyToClipboard(text: string): Promise<boolean> {
    // 1. 尝试现代 Clipboard API
    if (
        typeof navigator !== 'undefined' &&
        navigator.clipboard &&
        typeof window !== 'undefined' &&
        window.isSecureContext
    ) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch (err) {
            console.error('Clipboard API 复制失败:', err);
        }
    }

    // 2. 回退到传统的 execCommand('copy') 方案
    const previousFocused =
        typeof document !== 'undefined'
            ? (document.activeElement as HTMLElement | null)
            : null;
    const container = getClipboardFallbackContainer();
    const textArea = document.createElement('textarea');
    try {
        textArea.value = text;
        textArea.setAttribute('readonly', '');

        // 确保 textarea 在页面上不可见，但必须在当前可交互 DOM 子树中才能执行 copy
        textArea.style.position = 'fixed';
        textArea.style.left = '-9999px';
        textArea.style.top = '0';
        textArea.style.opacity = '0';
        container.appendChild(textArea);

        textArea.focus();
        textArea.select();
        textArea.setSelectionRange?.(0, text.length);

        return document.execCommand('copy');
    } catch (err) {
        console.error('execCommand 复制失败:', err);
        return false;
    } finally {
        textArea.remove();
        previousFocused?.focus?.({ preventScroll: true });
    }
}
