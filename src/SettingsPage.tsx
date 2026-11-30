import { invoke, isTauri } from '@tauri-apps/api/core';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import Icon from './Icon';

const colors = [
  { value: 'red', label: '빨강' },
  { value: 'orange', label: '주황' },
  { value: 'yellow', label: '노랑' },
  { value: 'green', label: '초록' },
  { value: 'teal', label: '청록' },
  { value: 'blue', label: '파랑' },
  { value: 'indigo', label: '남색' },
  { value: 'purple', label: '보라' },
  { value: 'pink', label: '분홍' },
] as const;
type AccentColor = typeof colors[number]['value'];
const storageKey = 'lmnotes.accent';

function loadAccent(): AccentColor {
  try {
    const stored = window.localStorage.getItem(storageKey);
    return colors.find((color) => color.value === stored)?.value ?? 'red';
  } catch {
    return 'red';
  }
}

export function useAccent() {
  const [accent, setAccent] = useState(loadAccent);

  useLayoutEffect(() => {
    document.documentElement.dataset.accent = accent;
  }, [accent]);

  useEffect(() => {
    if (!isTauri()) return;
    const color = accent === 'red'
      ? null
      : getComputedStyle(document.documentElement).getPropertyValue('--primary').trim();
    void invoke('set_dock_icon', { color }).catch((error: unknown) => {
      console.error('Dock 아이콘 색상을 변경할 수 없습니다.', error);
    });
  }, [accent]);

  function selectColor(color: AccentColor) {
    setAccent(color);
    try {
      window.localStorage.setItem(storageKey, color);
    } catch {
      // The current selection still applies if local storage is unavailable.
    }
  }

  return { accent, selectColor };
}

export default function SettingsPage({ accent, selectColor, prompt, defaultPrompt, onSavePrompt, speakerSetup, onClose }: {
  accent: AccentColor;
  selectColor: (color: AccentColor) => void;
  prompt: string;
  defaultPrompt: string;
  onSavePrompt: (value: string) => void;
  speakerSetup?: { modelReady: boolean; engineReady: boolean; busy: boolean; installing: boolean; onInstall: () => void };
  onClose: () => void;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  const [draft, setDraft] = useState(prompt);
  const [feedback, setFeedback] = useState('');
  const [error, setError] = useState('');
  const cleaned = draft.trim();

  useLayoutEffect(() => { heading.current?.focus(); }, []);

  return (
    <section className="settings-page" aria-labelledby="settings-title">
      <header className="settings-heading">
        <h1 id="settings-title" ref={heading} tabIndex={-1}>설정</h1>
        <button className="button button-outline" type="button" onClick={onClose}>회의로 돌아가기</button>
      </header>
      <section className="settings-section">
        <h2 id="accent-title">테마</h2>
        <div className="accent-grid" role="radiogroup" aria-labelledby="accent-title">
          {colors.map(({ value, label }) => (
            <label className="accent-option" key={value}>
              <input className="sr-only" type="radio" name="accent" value={value}
                checked={value === accent} onChange={() => selectColor(value)} />
              <span className="accent-swatch" data-color={value} aria-hidden="true">
                {value === accent && <Icon name="check" />}
              </span>
              <span>{label}</span>
            </label>
          ))}
        </div>
      </section>
      <form className="settings-section" onSubmit={(event) => {
        event.preventDefault();
        if (!cleaned || cleaned === prompt) return;
        try {
          onSavePrompt(cleaned);
          setDraft(cleaned);
          setError('');
          setFeedback('요약 프롬프트를 저장했습니다.');
        } catch {
          setError('요약 프롬프트를 저장할 수 없습니다.');
        }
      }}>
        <h2><label htmlFor="summary-prompt">요약 프롬프트</label></h2>
        <p id="summary-prompt-help">‘요약용 복사’를 누르면 이 문구 뒤에 현재 회의의 전사문을 붙입니다.</p>
        <textarea id="summary-prompt" value={draft} rows={10} required aria-describedby="summary-prompt-help"
          onChange={(event) => { setDraft(event.target.value); setFeedback(''); setError(''); }} />
        <div className="settings-form-actions">
          <button className="button button-outline" type="button" disabled={draft === defaultPrompt}
            onClick={() => { setDraft(defaultPrompt); setFeedback(''); setError(''); }}>기본 문구로 되돌리기</button>
          <button className="button button-primary" type="submit" disabled={!cleaned || cleaned === prompt}>프롬프트 저장</button>
        </div>
        {error && <p role="alert" className="media-error">{error}</p>}
        {feedback && <p role="status">{feedback}</p>}
      </form>
      {speakerSetup && <section className="settings-section">
        <h2>참여자 분리 모델</h2>
        {!speakerSetup.engineReady && <p>참여자 분리 실행 엔진을 준비해 주세요.</p>}
        {!speakerSetup.modelReady && <div>
          <button className="button button-outline" type="button" disabled={speakerSetup.busy} onClick={speakerSetup.onInstall}>
            {speakerSetup.installing ? '검증 중…' : '참여자 모델 팩 선택'}
          </button>
        </div>}
      </section>}
    </section>
  );
}
