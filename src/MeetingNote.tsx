import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent as ReactPointerEvent } from 'react';
import Icon from './Icon';

type NoteSize = { width: number; height: number };
const storageKey = 'lmnotes.meeting-note-size';
const defaultSize: NoteSize = { width: 320, height: 300 };
const minimumSize: NoteSize = { width: 200, height: 108 };
const resizeStep = 16;

function loadNoteSize(): NoteSize {
  try {
    const saved = JSON.parse(localStorage.getItem(storageKey) ?? 'null') as Partial<NoteSize> | null;
    if (saved && typeof saved.width === 'number' && typeof saved.height === 'number'
      && Number.isFinite(saved.width) && Number.isFinite(saved.height)) {
      return {
        width: Math.max(minimumSize.width, saved.width),
        height: Math.max(minimumSize.height, saved.height),
      };
    }
  } catch {
    // Notes remain usable when local preferences are unavailable.
  }
  return defaultSize;
}

function storeNoteSize(size: NoteSize) {
  try {
    localStorage.setItem(storageKey, JSON.stringify(size));
  } catch {
    // Resizing still works for the current window.
  }
}

function resizeDimension(current: number, delta: number, minimum: number, maximum: number) {
  return Math.round(Math.min(maximum, Math.max(minimum, current + delta)));
}

export default function MeetingNote({ value, error, saving, onChange, onClose, onDismiss }: {
  value: string;
  error: string;
  saving: boolean;
  onChange: (value: string) => void;
  onClose: () => void;
  onDismiss: () => void;
}) {
  const [size, setSize] = useState(loadNoteSize);
  const [maxHeight, setMaxHeight] = useState<number>();
  const [pinned, setPinned] = useState(false);
  const panel = useRef<HTMLElement>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  const pointerStartedInside = useRef(false);
  const drag = useRef<{ pointer: number; x: number; y: number; start: NoteSize; preference: NoteSize; next: NoteSize }>(null);

  useEffect(() => {
    if (pinned || saving) return;
    function isInside(event: Event) {
      return event.target instanceof Node && panel.current?.contains(event.target);
    }
    function rememberPointerStart(event: PointerEvent) {
      pointerStartedInside.current = Boolean(isInside(event));
    }
    function dismissOutside(event: MouseEvent) {
      if (!isInside(event) && (event.detail === 0 || !pointerStartedInside.current)) onDismiss();
    }
    document.addEventListener('pointerdown', rememberPointerStart, true);
    document.addEventListener('click', dismissOutside);
    return () => {
      document.removeEventListener('pointerdown', rememberPointerStart, true);
      document.removeEventListener('click', dismissOutside);
    };
  }, [pinned, saving, onDismiss]);

  useLayoutEffect(() => {
    const anchor = panel.current?.parentElement;
    if (!anchor || !field.current) return;
    const textarea = field.current;
    function measureHeight() {
      setMaxHeight(Math.max(minimumSize.height, Math.floor(window.innerHeight - textarea.getBoundingClientRect().top - 28)));
    }
    measureHeight();
    const observer = new ResizeObserver(measureHeight);
    observer.observe(anchor);
    window.addEventListener('resize', measureHeight);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', measureHeight);
    };
  }, []);

  function visibleSize(): NoteSize {
    return {
      width: panel.current?.getBoundingClientRect().width ?? size.width,
      height: field.current?.getBoundingClientRect().height ?? size.height,
    };
  }

  function resized(start: NoteSize, preference: NoteSize, dx: number, dy: number): NoteSize {
    return {
      width: dx ? resizeDimension(start.width, dx, minimumSize.width, panel.current?.parentElement?.clientWidth ?? start.width) : preference.width,
      height: dy ? resizeDimension(start.height, dy, minimumSize.height, maxHeight ?? start.height) : preference.height,
    };
  }

  function startDrag(event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.button !== 0 || drag.current) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = {
      pointer: event.pointerId, x: event.clientX, y: event.clientY, start: visibleSize(), preference: size, next: size,
    };
  }

  function moveDrag(event: ReactPointerEvent<HTMLButtonElement>) {
    const active = drag.current;
    if (!active || active.pointer !== event.pointerId) return;
    active.next = resized(active.start, active.preference, active.x - event.clientX, event.clientY - active.y);
    setSize(active.next);
  }

  function endDrag(event: ReactPointerEvent<HTMLButtonElement>) {
    const active = drag.current;
    if (active?.pointer !== event.pointerId) return;
    storeNoteSize(active.next);
    drag.current = null;
  }

  function resizeWithKeyboard(event: KeyboardEvent<HTMLButtonElement>) {
    const dx = event.key === 'ArrowLeft' ? resizeStep : event.key === 'ArrowRight' ? -resizeStep : 0;
    const dy = event.key === 'ArrowDown' ? resizeStep : event.key === 'ArrowUp' ? -resizeStep : 0;
    if (!dx && !dy) return;
    event.preventDefault();
    const next = resized(visibleSize(), size, dx, dy);
    setSize(next);
    storeNoteSize(next);
  }

  return (
    <section ref={panel} id="meeting-note" className="meeting-note" aria-labelledby="meeting-note-title"
      aria-busy={saving} style={{ width: `min(${size.width}px, 100%)` }}>
      <div className="meeting-note-header">
        <h2 id="meeting-note-title">메모</h2>
        <div className="meeting-note-actions">
          <button type="button" className="detail-icon-button meeting-note-pin" aria-label="메모 창 고정"
            aria-pressed={pinned} title={pinned ? '메모 창 고정 해제' : '메모 창 고정'}
            disabled={saving} onClick={() => setPinned((value) => !value)}>
            <Icon name="pin" />
          </button>
          <button type="button" className="detail-icon-button" aria-label="메모 저장 및 닫기"
            title="메모 저장 및 닫기" disabled={saving} onClick={onClose}>
            <Icon name="close" />
          </button>
        </div>
      </div>
      <textarea ref={field} aria-labelledby="meeting-note-title" placeholder="메모 입력" autoFocus readOnly={saving}
        style={{ height: size.height, maxHeight }} value={value} onChange={(event) => onChange(event.target.value)} />
      {error && <p className="meeting-note-error" role="alert">메모를 저장하지 못했습니다. {error}</p>}
      <button type="button" className="meeting-note-resize" aria-label="메모 크기 조절"
        title="드래그 또는 방향키로 크기 조절" onPointerDown={startDrag} onPointerMove={moveDrag}
        onLostPointerCapture={endDrag} onKeyDown={resizeWithKeyboard}>
        <Icon name="resize" />
      </button>
    </section>
  );
}
