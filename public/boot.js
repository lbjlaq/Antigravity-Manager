(function () {
  try {
    const isMini =
      window.location.search.includes('mini') ||
      (typeof window !== 'undefined' &&
        window.__TAURI_INTERNALS__ &&
        window.__TAURI_INTERNALS__.metadata &&
        window.__TAURI_INTERNALS__.metadata.currentWindow &&
        window.__TAURI_INTERNALS__.metadata.currentWindow.label === 'mini');
    const savedTheme = localStorage.getItem('app-theme-preference');
    const systemDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    const shouldBeDark =
      savedTheme === 'dark' ||
      ((!savedTheme || savedTheme === 'system') && systemDark);

    if (isMini) {
      document.documentElement.classList.add('mini-window');
      document.documentElement.style.backgroundColor = 'transparent';
    } else {
      document.documentElement.style.backgroundColor = shouldBeDark
        ? '#0b0c0e'
        : '#FAFBFC';
    }

    if (shouldBeDark) {
      document.documentElement.classList.add('dark');
      document.documentElement.setAttribute('data-theme', 'dark');
    } else {
      document.documentElement.classList.remove('dark');
      document.documentElement.setAttribute('data-theme', 'light');
    }

    // Restore UI zoom immediately during boot (keep in sync with src/utils/zoom.ts)
    if (!isMini) {
      const ZOOM_PRESETS = [85, 90, 100, 110, 120, 130, 140, 150];
      const rawZoom = parseInt(localStorage.getItem('app-ui-zoom') || '', 10);
      if (!isNaN(rawZoom)) {
        let zoom = ZOOM_PRESETS[0];
        for (let i = 1; i < ZOOM_PRESETS.length; i++) {
          if (Math.abs(rawZoom - ZOOM_PRESETS[i]) < Math.abs(rawZoom - zoom)) {
            zoom = ZOOM_PRESETS[i];
          }
        }
        if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) {
          window.__TAURI_INTERNALS__
            .invoke('plugin:webview|set_webview_zoom', { value: zoom / 100 })
            .catch(function () {
              document.documentElement.style.zoom = zoom + '%';
            });
        } else {
          document.documentElement.style.zoom = zoom + '%';
        }
      }
    }
  } catch (e) {
    console.error('Failed to apply theme during boot:', e);
  }
})();
