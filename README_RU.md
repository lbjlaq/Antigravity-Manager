# Antigravity Tools Local (`Antigravity-Manager`, форк `v5.0.8`)

<div align="center">
  <p>
    <a href="./README.md">English</a> |
    <a href="./README_ZH.md">简体中文</a> |
    <strong>Русский</strong>
  </p>
</div>

Локальное настольное приложение (Tauri v2 + Rust + React) и headless API-шлюз для управления аккаунтами Antigravity и проксирования запросов от совместимых AI-клиентов (OpenAI Chat Completions / Responses, Anthropic Claude, Google Gemini).

> Эта ветка (`custom/hardened-slim`) основана на оригинальном [lbjlaq/Antigravity-Manager](https://github.com/lbjlaq/Antigravity-Manager) (`v5.0.8`, commit `0d7ccaf`), очищена от рекламы/блоата и усилена по безопасности для локального личного использования.
>
> **Лицензия:** `CC-BY-NC-SA-4.0` (некоммерческое использование, сохранение лицензии при распространении изменённых версий).

---

## Возможности

- **Управление пулом аккаунтов:** добавление через OAuth, импорт/экспорт, мониторинг квот, приоритетов и статусов, переключение активного аккаунта в локальном клиенте.
- **Единый локальный API-шлюз (по умолчанию `127.0.0.1:8045`):**
  - OpenAI: `/v1/chat/completions`, `/v1/completions`, `/v1/responses` (+ WebSocket), `/v1/models`, `/v1/images/*`, `/v1/audio/transcriptions`
  - Anthropic Claude: `/v1/messages`, `/v1/messages/count_tokens`, `/v1/models/claude`
  - Google Gemini: `/v1beta/models`, `/v1beta/models/:model:generateContent`, `:streamGenerateContent`, `:countTokens`
  - Служебные: `/health`, `/healthz`, `/v1/quota`, `/v1/thinking/*`, `/internal/warmup` (только unproxied loopback)
- **Умная ротация и защита квот:** режимы `CacheFirst`, `Balance`, `PerformanceFirst`, P2C + HRW-хэширование, sticky-сессии (TTL 6 ч), circuit breaker и `QoSGuardian`, сохранение `thoughtSignature` и reasoning-блоков в `ThinkingStore`.
- **Режимы `prompt_sanitizer`:** переключение между `active` (стандартная очистка), `passthrough` (без изменения промптов) и `debug_diff` (очистка + лог сводки before/after).
- **Синхронизация с CLI-клиентами:** сохранены все интеграции — `claude`, `codex`, `opencode`, `openclaw`, `hermes`, `droid`, `agy`.
- **Два формата запуска:**
  - **Desktop (`antigravity-tools`)** — нативное окно, трей, мини-окно (`mini`).
  - **Headless (`antigravity-server`)** — лёгкий фоновый сервер с Web UI из `dist/` или чистый прокси без UI (`--no-web` / `--pure-proxy`).
- **Языки интерфейса:** английский (`en`) и русский (`ru`).

---

## Переменные окружения

| Переменная | Назначение | По умолчанию |
|---|---|---|
| `ABV_PORT` / `PORT` | Порт HTTP-шлюза | `8045` |
| `ABV_HOST` | Адрес бинда (`127.0.0.1` или `0.0.0.0`) | Desktop: `127.0.0.1`, Headless: `0.0.0.0` |
| `ABV_BIND_LOCAL_ONLY` | В headless-режиме принудительно слушать `127.0.0.1` | `false` |
| `ABV_DISABLE_WEB` | Отключить раздачу Web UI в headless-режиме | `false` |
| `ABV_API_KEY` / `API_KEY` | API-ключ для прокси | из `gui_config.json` |
| `ABV_WEB_PASSWORD` / `WEB_PASSWORD` | Пароль для Web UI | равен `API_KEY` |
| `ABV_AUTH_MODE` / `AUTH_MODE` | Режим авторизации (`off`, `strict`, `all_except_health`, `auto`) | Desktop: `auto`, Headless: `all_except_health` |
| `ABV_CORS_ORIGINS` | Доп. разрешённые CORS origins (через запятую) | только loopback и Tauri |
| `ABV_ALLOW_LOCAL_FILES` | Разрешить чтение локальных медиафайлов по `file://` (только unproxied loopback) | `false` |
| `ABV_MAX_BODY_SIZE` | Максимальный размер тела HTTP-запроса (байты, минимум 1 МБ) | `67108864` (64 МБ) |
| `ABV_PROMPT_SANITIZER_MODE` | Режим санитайзера (`active`, `passthrough`, `debug_diff`) | `active` |
| `ABV_DATA_DIR` | Каталог с конфигами, аккаунтами и БД | `~/.antigravity_tools` |

---

## Запуск и сборка

### Требования
- Rust (`rustc` / `cargo`) — проверено наличие `1.100.1`
- Node.js + npm — проверено наличие `v24.23.0` / `11.21.3`
- (Опционально) Системный `cloudflared` для туннелей: `brew install cloudflared`

### Проверка и сборка фронтенда
```bash
npm install
npx tsc --noEmit
npm run build
```

> При первой сборке стоит проверить совместимость связки `tailwindcss@^3.4.19` + `daisyui@^5.5.13` (оставлена из апстрима).

### Проверка и тесты бэкенда
```bash
cd src-tauri
cargo fmt -- --check
cargo clippy --all-targets
cargo test --lib -- --test-threads=1 \
  proxy::middleware::auth::tests \
  proxy::config::tests \
  utils::crypto::tests \
  proxy::mappers::prompt_sanitizer::tests \
  proxy::tests::quota_protection
```

### Сборка бинарников
```bash
# 1. Headless-сервер (из src-tauri/)
cargo build --release --bin antigravity-server

# Запуск чистого прокси на localhost без Web UI:
./target/release/antigravity-server --host 127.0.0.1 --port 8045 --no-web

# 2. Desktop-приложение .app / .dmg (из корня репозитория)
npm run tauri build
```

Данные хранятся в `~/.antigravity_tools` (оба режима используют общий каталог).

---

## Что изменено относительно оригинальной версии (`v5.0.8` / `0d7ccaf`)

Сводка изменений в ветке `custom/hardened-slim` (**89 файлов изменено, `+463` / `−30 687` строк**).

### 1. Безопасность (Hardening)
- **Ограничен CORS** (`src-tauri/src/proxy/middleware/cors.rs`): wildcard `allow_origin(Any)` заменён на проверку loopback (`localhost`, `127.0.0.1`, `::1`), Tauri origin и опционального списка из `ABV_CORS_ORIGINS`.
- **Отключено автоматическое чтение локальных файлов по `file://`** (`src-tauri/src/proxy/stage_trace.rs`): теперь `allow_local_files` выключен по умолчанию и активируется только при `ABV_ALLOW_LOCAL_FILES=1` на прямом (непроксированном) loopback.
- **Закрыт обход `/internal/warmup` через локальные туннели** (`src-tauri/src/proxy/middleware/auth.rs`, `service_status.rs`): `is_direct_loopback` заменён на `is_unproxied_direct_loopback`.
- **Снижен лимит тела HTTP-запроса** (`src-tauri/src/proxy/server.rs`): `DEFAULT_MAX_BODY_SIZE` уменьшен с **256 МБ до 64 МБ**.
- **Защита импорта БД** (`src-tauri/src/proxy/server.rs`): в `admin_import_custom_db` добавлены `canonicalize()` и проверка `is_file()`.
- **Усилена валидация proxy health-check URL** (`src-tauri/src/proxy/proxy_pool.rs`): разрешены только `http`/`https`, заблокированы loopback и link-local metadata адреса (`169.254.169.254`).
- **Исправлен fail-open баг авторизации Web UI** (`src/components/common/AdminAuthGuard.tsx`): вход засчитывается только при `200`/`204`; любые ошибки (`401`, `403`, `404`, `500`, `502` и др.) отклоняются.
- **Убран открытый ACL в macOS Keychain** (`src-tauri/src/modules/integration.rs`): удалены `create_unrestricted_access` и флаг `-A` при записи секретов — используется стандартный ACL ОС.
- **Усилено шифрование в `utils/crypto.rs`**: вместо `SHA256(machine_uid)` введён случайный CSPRNG мастер-ключ в `.master_key` с правами `0o600` (чтение старых шифротекстов сохранено для совместимости).
- **Права `0o600` на debug-логи и манифест** (`src-tauri/src/proxy/debug_logger.rs`).
- **Усилена конфигурация Tauri**:
  - `src-tauri/tauri.conf.json`: из `script-src` в CSP убран `'unsafe-inline'`, стартовый скрипт вынесен в `public/boot.js`.
  - `src-tauri/capabilities/default.json` и `mini.json`: права окна `mini` вынесены в минимальный capability, удалён `updater:default`.
  - `src-tauri/Entitlements.plist`: удалено исключение `kCFPreferencesAnyApplication`.
  - Изменены идентификаторы форка: `productName: "Antigravity Tools Local"`, `identifier: "local.custom.antigravity-manager"`.

### 2. Удалённые потенциально опасные и ненужные модули
- **Полностью удалён патчинг чужих бинарников** (`src-tauri/src/commands/patch.rs` — патчинг и ad-hoc `codesign` для `agy` и Claude Desktop/CLI), включая привязки в `commands/mod.rs`, `lib.rs` и UI-блоки в `Settings.tsx` / `AgentSettings.tsx`.
- **Удалён встроенный невалидируемый загрузчик `cloudflared`** (`modules/cloudflared.rs`, `commands/cloudflared.rs`, `server.rs`, `request.ts`, `ApiProxy.tsx`): теперь используется только системный бинарник (`/opt/homebrew/bin/cloudflared`, `/usr/local/bin/cloudflared` или из `PATH`).
- **Отключён и удалён автоапдейтер** (`tauri-plugin-updater`, `reqwest_0_13`, `UpdateNotification.tsx`, стартовые запросы `should_check_updates` и `check_hub_update` в `App.tsx`, `createUpdaterArtifacts: false`).

### 3. Исправления стабильности и новые возможности
- **Устранён риск блокировки `RwLock` через `.await`** (`src-tauri/src/proxy/middleware/ip_filter.rs`): guard `security.read().await` освобождается до передачи запроса в `next.run(request).await`.
- **Убрана лишняя буферизация POST в `monitor_middleware`** (`src-tauri/src/proxy/middleware/monitor.rs`): тело читается только когда `logging_enabled == true`; определение `client_ip` приведено к `ip_filter::extract_client_ip`.
- **Убраны паники `.unwrap()`** в `token_manager.rs` (проверка `protected_models`) и `handlers/gemini.rs`.
- **Добавлен глобальный лимит памяти в `ThinkingStore`** (`src-tauri/src/proxy/thinking_store.rs`): `MAX_TOTAL_BYTES = 512 MiB` (в оригинале глобального потолка не было).
- **Убрано лишнее клонирование JSON-пейлоада** (`src-tauri/src/proxy/mappers/prompt_sanitizer.rs`): `inner.clone()` заменён на `std::mem::take`.
- **Добавлен переключатель режима `prompt_sanitizer`** (`active` / `passthrough` / `debug_diff`) в `proxy/config.rs`, `prompt_sanitizer.rs`, `src/types/config.ts` и `PromptRewriteSettings.tsx` (поддерживается env `ABV_PROMPT_SANITIZER_MODE`).
- **Доработан `Pedal Mode`**: логика сохранена, но удалён фоновый 60-секундный опрос/автопопап в `Layout.tsx`.
- **Фиксы фронтенда**:
  - `Layout.tsx`: проверка `isTauri()` перед `getCurrentWindow().startDragging()`.
  - `Navbar.tsx`: учёт системной темы при `config.theme === 'system'`.
  - `ThemeManager.tsx` и `App.css`: унифицирован цвет тёмного фона (`#0b0c0e`).
  - `useDebugConsole.ts`: убран дублированный импорт `../utils/request`.
  - `AgentSettings.tsx`: удалён прямой импорт `invoke` из `@tauri-apps/api/core`.
  - `index.html` и `Settings.tsx`: исправлены пути `/icon.png` → `./icon.png`.
  - `vite.config.ts`: добавлен `manualChunks` (`charts`, `icons`, `motion`).

### 4. Очистка от рекламы, блоата и лишних зависимостей
- Удалена партнёрская вкладка `ApiKeyFun.tsx` (`/apikey-fun`), баннер `ProxyLaneSponsorBanner.tsx` (+ `proxylane-mark.svg`), протухший промо-бейдж `DOUBLE11_2026`, карточка и модалка донатов вместе с QR-кодами (`public/images/donate/`).
- Удалён полный дубликат `public/public/` (**−3.6 МБ**), шрифт `Effra` (**−1.4 МБ**) и его `@font-face` в `App.css`, неиспользуемые SVG (`public/tauri.svg`, `public/vite.svg`, `src/assets/react.svg`).
- Удалены мёртвые файлы: `NetworkMonitor.tsx`, `networkMonitorStore.ts`, `SuggestionDeleteThinkingModal.tsx`, `Announcements.tsx`, `src-tauri/src/proxy/mappers/openai/analyze_request.py`.
- Удалены 10 лишних локалей — оставлены только **`en` и `ru`** (`src/i18n.ts`, `constants.ts`, `AdminAuthGuard.tsx`).
- Из `package.json` удалены **13 неиспользуемых пакетов**: `antd`, `@ant-design/icons`, `antd-style`, `@emotion/react`, `@emotion/styled`, `@lobehub/ui`, `@lobehub/fluent-emoji`, `react-is`, `react-router`, `@tauri-apps/plugin-autostart`, `@tauri-apps/plugin-fs`, `vue`, `vitepress` (а также `@tauri-apps/plugin-updater`).
- Из `src-tauri/Cargo.toml` удалён неиспользуемый крейт `toml = "0.8"` (плюс `tauri-plugin-updater` и `reqwest_0_13`).

### 5. Что намеренно не менялось
- Все CLI-синхронизации (`claude`, `codex`, `opencode`, `openclaw`, `hermes`, `droid`, `agy`).
- Логика `vendor/am-local-usage/` (проверена — чистый локальный read-only генератор отчётов).
- Схема хранения `user_tokens.db` (хэширование `UserToken` отложено на отдельную миграцию, чтобы не сломать существующие базы).
