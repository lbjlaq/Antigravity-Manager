import { isTauri } from './env';

// #4283: Tools can read back its own selection after a restart. That is not
// confirmation from Classic, even when the refreshed account IDs match.
export function needsClassicConfirmation(targetIde?: string): boolean {
    return targetIde === 'classic' && isTauri() && /Windows/i.test(navigator.userAgent);
}
