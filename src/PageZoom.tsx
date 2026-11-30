import { useEffect, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { getCurrentWebview } from '@tauri-apps/api/webview';

const levels = [0.25, 1 / 3, 0.5, 2 / 3, 0.75, 0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4, 5];
const defaultLevel = levels.indexOf(1);
const storageKey = 'lmnotes.page-zoom';

function restoreLevel() {
  try {
    const value = Number(localStorage.getItem(storageKey));
    const index = levels.indexOf(value);
    return index >= 0 ? index : defaultLevel;
  } catch {
    return defaultLevel;
  }
}

function shortcut(event: KeyboardEvent) {
  if (!event.metaKey || event.ctrlKey || event.altKey || event.isComposing) return;
  if (event.key === '0' || event.code === 'Numpad0') return 'reset';
  if (event.key === '+' || event.key === '=' || event.code === 'NumpadAdd') return 'in';
  if (event.key === '-' || event.key === '−' || event.code === 'NumpadSubtract') return 'out';
}

export default function PageZoom() {
  const [feedback, setFeedback] = useState<{ zoom: number; failed?: boolean }>();

  useEffect(() => {
    if (!isTauri()) return;
    const webview = getCurrentWebview();
    let requested = restoreLevel();
    let applied = defaultLevel;
    let pending = Promise.resolve();
    let timer: number | undefined;
    let disposed = false;

    function announce(failed?: boolean) {
      window.clearTimeout(timer);
      setFeedback({ zoom: levels[applied], failed });
      timer = window.setTimeout(() => setFeedback(undefined), 1400);
    }

    function apply(level: number, showFeedback: boolean) {
      pending = pending.then(async () => {
        if (disposed) return;
        if (level !== applied) {
          try {
            await webview.setZoom(levels[level]);
          } catch {
            if (!disposed && showFeedback) announce(true);
            return;
          }
          if (disposed) return;
          applied = level;
          try {
            localStorage.setItem(storageKey, String(levels[level]));
          } catch {
            // Keep the current zoom usable even when preferences cannot be written.
          }
        }
        if (showFeedback) announce();
      });
    }

    function onKeyDown(event: KeyboardEvent) {
      const action = shortcut(event);
      if (!action) return;
      event.preventDefault();
      if (action === 'reset') requested = defaultLevel;
      else requested = Math.max(0, Math.min(levels.length - 1, requested + (action === 'in' ? 1 : -1)));
      apply(requested, true);
    }

    apply(requested, false);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, []);

  if (!feedback) return null;
  return (
    <output className="page-zoom-status" style={{ scale: 1 / feedback.zoom }}>
      {feedback.failed ? '화면 크기를 조절할 수 없습니다.' : `${Math.round(feedback.zoom * 100)}%`}
    </output>
  );
}
