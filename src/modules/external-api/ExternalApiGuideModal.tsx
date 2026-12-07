import {
  AlertTriangle,
  ArrowLeftRight,
  BookOpen,
  Copy,
  KeyRound,
  Link2,
  X,
} from 'lucide-react';
import { showToast } from '../../components/common/ToastContainer';
import { useExternalApiT } from './i18n';

interface ExternalApiGuideModalProps {
  isOpen: boolean;
  proxyPort: number;
  onClose: () => void;
}

export function ExternalApiGuideModal({
  isOpen,
  proxyPort,
  onClose,
}: ExternalApiGuideModalProps) {
  const { tExt } = useExternalApiT();

  if (!isOpen) return null;

  const port = proxyPort || 8045;
  const openaiUrl = `http://127.0.0.1:${port}/v1`;
  const claudeUrl = `http://127.0.0.1:${port}`;
  const geminiUrl = `http://127.0.0.1:${port}/v1beta`;

  const copyUrl = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      showToast(tExt('guide.copiedToast', { url }), 'success');
    } catch {
      showToast(tExt('guide.copyFailedToast'), 'error');
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-sm p-4"
      onClick={onClose}
    >
      <div
        className="bg-white dark:bg-base-100 rounded-2xl shadow-2xl border border-gray-200 dark:border-base-300 w-full max-w-3xl max-h-[88vh] flex flex-col overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="px-6 py-4 border-b border-gray-100 dark:border-base-200 flex items-center justify-between">
          <div className="flex items-center gap-2.5">
            <div className="w-8 h-8 rounded-xl bg-blue-50 dark:bg-blue-950/40 text-blue-600 dark:text-blue-400 flex items-center justify-center">
              <BookOpen className="w-4 h-4" />
            </div>
            <div>
              <h3 className="text-base font-bold text-gray-900 dark:text-base-content">
                {tExt('guide.title')}
              </h3>
              <p className="text-xs text-gray-500 dark:text-gray-400">
                {tExt('guide.subtitle')}
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-400 hover:text-gray-600 dark:hover:text-gray-200 hover:bg-gray-100 dark:hover:bg-base-200"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-6 space-y-5 text-xs">
          {/* Section 1: Base URL Cheat Sheet */}
          <section className="rounded-xl border border-blue-200/70 dark:border-blue-800/40 bg-blue-50/40 dark:bg-blue-950/20 p-4 space-y-3">
            <div className="flex items-center gap-2 font-semibold text-sm text-blue-800 dark:text-blue-300">
              <Link2 className="w-4 h-4" />
              <span>{tExt('guide.sec1Title')}</span>
            </div>
            <p className="text-gray-600 dark:text-gray-300 leading-relaxed">
              {tExt('guide.sec1Desc')}
            </p>
            <div className="grid grid-cols-1 gap-2">
              {[
                {
                  label: tExt('guide.urlOpenaiLabel'),
                  url: openaiUrl,
                  note: tExt('guide.urlOpenaiNote'),
                },
                {
                  label: tExt('guide.urlClaudeLabel'),
                  url: claudeUrl,
                  note: tExt('guide.urlClaudeNote'),
                },
                {
                  label: tExt('guide.urlGeminiLabel'),
                  url: geminiUrl,
                  note: tExt('guide.urlGeminiNote'),
                },
              ].map((item) => (
                <div
                  key={item.url}
                  className="flex flex-col sm:flex-row sm:items-center justify-between gap-2 p-2.5 rounded-lg bg-white dark:bg-base-100 border border-blue-100 dark:border-base-300"
                >
                  <div className="min-w-0">
                    <div className="font-semibold text-gray-800 dark:text-base-content">
                      {item.label}
                    </div>
                    <div className="text-[11px] text-gray-500 dark:text-gray-400">
                      {item.note}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5 shrink-0">
                    <code className="px-2 py-1 rounded bg-gray-100 dark:bg-base-200 font-mono text-[11px] text-gray-800 dark:text-gray-200 select-all">
                      {item.url}
                    </code>
                    <button
                      type="button"
                      onClick={() => copyUrl(item.url)}
                      className="p-1.5 rounded-md border border-gray-200 dark:border-base-300 hover:bg-gray-100 dark:hover:bg-base-200 text-gray-600 dark:text-gray-300"
                      title={tExt('guide.copyBtn')}
                    >
                      <Copy className="w-3.5 h-3.5" />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </section>

          {/* Section 2: 4-Protocol Bridge */}
          <section className="rounded-xl border border-emerald-200/70 dark:border-emerald-800/40 bg-emerald-50/40 dark:bg-emerald-950/20 p-4 space-y-2">
            <div className="flex items-center gap-2 font-semibold text-sm text-emerald-800 dark:text-emerald-300">
              <ArrowLeftRight className="w-4 h-4" />
              <span>{tExt('guide.sec2Title')}</span>
            </div>
            <p className="text-gray-600 dark:text-gray-300 leading-relaxed">
              {tExt('guide.sec2Body1')}
            </p>
            <p className="text-gray-600 dark:text-gray-300 leading-relaxed">
              {tExt('guide.sec2Body2')}
            </p>
          </section>

          {/* Section 3: Troubleshooting (429 / 404 / 405 / thought_signature) */}
          <section className="rounded-xl border border-amber-200/70 dark:border-amber-800/40 bg-amber-50/40 dark:bg-amber-950/20 p-4 space-y-2.5">
            <div className="flex items-center gap-2 font-semibold text-sm text-amber-800 dark:text-amber-300">
              <AlertTriangle className="w-4 h-4" />
              <span>{tExt('guide.sec3Title')}</span>
            </div>
            <ul className="space-y-2 text-gray-700 dark:text-gray-300 leading-relaxed list-disc pl-4">
              <li>
                <span className="font-semibold">{tExt('guide.err429Title')}: </span>
                <span>{tExt('guide.err429Desc')}</span>
              </li>
              <li>
                <span className="font-semibold">{tExt('guide.err404Title')}: </span>
                <span>{tExt('guide.err404Desc', { geminiUrl, openaiUrl })}</span>
              </li>
              <li>
                <span className="font-semibold">{tExt('guide.errSigTitle')}: </span>
                <span>{tExt('guide.errSigDesc')}</span>
              </li>
            </ul>
          </section>

          {/* Section 4: Key Remarks & Split / Merge */}
          <section className="rounded-xl border border-purple-200/70 dark:border-purple-800/40 bg-purple-50/40 dark:bg-purple-950/20 p-4 space-y-2">
            <div className="flex items-center gap-2 font-semibold text-sm text-purple-800 dark:text-purple-300">
              <KeyRound className="w-4 h-4" />
              <span>{tExt('guide.sec4Title')}</span>
            </div>
            <p className="text-gray-600 dark:text-gray-300 leading-relaxed">
              {tExt('guide.sec4Body')}
            </p>
          </section>
        </div>

        {/* Footer */}
        <div className="px-6 py-3 border-t border-gray-100 dark:border-base-200 flex justify-end">
          <button
            type="button"
            onClick={onClose}
            className="px-4 py-1.5 rounded-lg bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold"
          >
            {tExt('page.close')}
          </button>
        </div>
      </div>
    </div>
  );
}
