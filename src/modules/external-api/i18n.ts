import { useCallback } from 'react';
import { useTranslation } from 'react-i18next';
import i18nInstance from '../../i18n';
import { EXTERNAL_API_AR } from './locales/ar';
import {
  EXTERNAL_API_EN,
  type ExternalApiDict,
  type ExternalApiMessageKey,
} from './locales/en';
import { EXTERNAL_API_ES } from './locales/es';
import { EXTERNAL_API_JA } from './locales/ja';
import { EXTERNAL_API_KO } from './locales/ko';
import { EXTERNAL_API_MY } from './locales/my';
import { EXTERNAL_API_PT } from './locales/pt';
import { EXTERNAL_API_RU } from './locales/ru';
import { EXTERNAL_API_TR } from './locales/tr';
import { EXTERNAL_API_VI } from './locales/vi';
import { EXTERNAL_API_ZH } from './locales/zh';
import { EXTERNAL_API_ZH_TW } from './locales/zh-TW';

export type ExternalApiLocale =
  | 'en'
  | 'zh'
  | 'zh-TW'
  | 'ja'
  | 'ko'
  | 'ru'
  | 'es'
  | 'pt'
  | 'tr'
  | 'vi'
  | 'ar'
  | 'my';

export type { ExternalApiMessageKey };

const DICTIONARIES: Record<ExternalApiLocale, ExternalApiDict> = {
  en: EXTERNAL_API_EN,
  zh: EXTERNAL_API_ZH,
  'zh-TW': EXTERNAL_API_ZH_TW,
  ja: EXTERNAL_API_JA,
  ko: EXTERNAL_API_KO,
  ru: EXTERNAL_API_RU,
  es: EXTERNAL_API_ES,
  pt: EXTERNAL_API_PT,
  tr: EXTERNAL_API_TR,
  vi: EXTERNAL_API_VI,
  ar: EXTERNAL_API_AR,
  my: EXTERNAL_API_MY,
};

export function resolveExternalApiLocale(lang?: string): ExternalApiLocale {
  const raw = (lang || i18nInstance.resolvedLanguage || i18nInstance.language || 'en').trim();
  if (!raw) return 'en';
  const lower = raw.toLowerCase();
  if (lower === 'zh-tw' || lower === 'zh-hk' || lower === 'zh-mo' || lower.includes('hant')) {
    return 'zh-TW';
  }
  if (lower === 'zh' || lower === 'zh-cn' || lower.startsWith('zh-')) {
    return 'zh';
  }
  if (lower === 'ms' || lower.startsWith('ms-') || lower === 'my' || lower.startsWith('my-')) {
    return 'my';
  }
  const base = lower.split('-')[0];
  switch (base) {
    case 'ja':
    case 'ko':
    case 'ru':
    case 'es':
    case 'pt':
    case 'tr':
    case 'vi':
    case 'ar':
    case 'en':
      return base;
    default:
      return 'en';
  }
}

export function tExternalApi(
  key: ExternalApiMessageKey,
  vars?: Record<string, string | number>,
  lang?: string,
): string {
  const locale = resolveExternalApiLocale(lang);
  let text = DICTIONARIES[locale][key] ?? EXTERNAL_API_EN[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      text = text.replace(new RegExp(`\\{\\{${k}\\}\\}`, 'g'), String(v));
    }
  }
  return text;
}

export function useExternalApiT() {
  const { i18n } = useTranslation();
  const lang = i18n.resolvedLanguage || i18n.language;
  const locale = resolveExternalApiLocale(lang);
  const tExt = useCallback(
    (key: ExternalApiMessageKey, vars?: Record<string, string | number>) =>
      tExternalApi(key, vars, lang),
    [lang],
  );
  return { tExt, locale };
}
