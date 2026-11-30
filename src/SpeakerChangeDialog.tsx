import { useLayoutEffect, useRef, useState } from 'react';
import Icon from './Icon';

type SpeakerScope = 'turn' | 'following' | 'all';
type SpeakerTarget = { kind: 'existing'; id: number } | { kind: 'new'; name: string };
export type SpeakerChange = { firstSegment: number; lastSegment: number; source: number | null; scope: SpeakerScope; target: SpeakerTarget };
export type SpeakerSelection = Pick<SpeakerChange, 'firstSegment' | 'lastSegment' | 'source'> & { anchor: HTMLElement };

export function SpeakerAvatar({ id, name }: { id?: number; name?: string }) {
  const initial = id != null && name && name !== `참여자 ${id}` ? Array.from(name)[0] : id;
  return <span className="speaker-avatar" data-tone={id == null ? undefined : (id - 1) % 4} aria-hidden="true">{initial ?? '·'}</span>;
}

const scopes = [
  ['turn', '이 구간만'], ['following', '이 구간부터'], ['all', '전체 구간'],
] as const;

export default function SpeakerChangeDialog({ selection, speakers, onChange, onRename, onClose }: {
  selection: SpeakerSelection;
  speakers: Record<number, string>;
  onChange: (change: SpeakerChange) => Promise<void>;
  onRename: (id: number, name: string) => Promise<void>;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const addInput = useRef<HTMLInputElement>(null);
  const addTrigger = useRef<HTMLButtonElement>(null);
  const options = useRef<HTMLDivElement>(null);
  const sourceRow = useRef<HTMLDivElement>(null);
  const renameInput = useRef<HTMLInputElement>(null);
  const renameTrigger = useRef<HTMLButtonElement>(null);
  const [name, setName] = useState('');
  const [adding, setAdding] = useState(false);
  const [selected, setSelected] = useState(selection.source);
  const [scope, setScope] = useState<SpeakerScope>('turn');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [editing, setEditing] = useState<{ id: number; name: string } | null>(null);
  const editingId = editing?.id;
  const renameDraft = editing?.name.trim() ?? '';
  const canRename = editingId != null && !!renameDraft && renameDraft !== speakers[editingId];
  const draft = name.trim();
  const matching = draft ? Object.entries(speakers).find(([, label]) => label === draft) : undefined;
  const targetId = adding ? (matching ? Number(matching[0]) : null) : selected;
  const target: SpeakerTarget | undefined = targetId != null && targetId !== selection.source
    ? { kind: 'existing', id: targetId }
    : adding && draft && !matching ? { kind: 'new', name: draft } : undefined;
  const addAvatar = <span className="speaker-avatar" aria-hidden="true"><Icon name="plus" /></span>;

  useLayoutEffect(() => {
    const panel = dialog.current;
    if (!panel) return;
    function position() {
      if (!panel) return;
      const anchor = selection.anchor.getBoundingClientRect();
      const margin = 12;
      const maxTop = window.innerHeight - panel.offsetHeight - margin;
      const below = anchor.bottom + 8;
      const above = anchor.top - panel.offsetHeight - 8;
      panel.style.left = `${Math.max(margin, Math.min(anchor.left, window.innerWidth - panel.offsetWidth - margin))}px`;
      panel.style.top = `${Math.max(margin, Math.min(below <= maxTop || above < margin ? below : above, maxTop))}px`;
    }
    if (!panel.open) panel.showModal();
    position();
    const list = options.current;
    const row = sourceRow.current;
    if (list && row) {
      const listBounds = list.getBoundingClientRect();
      const rowBounds = row.getBoundingClientRect();
      const bottom = listBounds.top + list.clientHeight;
      if (rowBounds.bottom > bottom) {
        list.scrollTop += rowBounds.bottom - bottom;
      } else if (rowBounds.top < listBounds.top) {
        list.scrollTop -= listBounds.top - rowBounds.top;
      }
    }
    const sizeObserver = new ResizeObserver(position);
    sizeObserver.observe(panel);
    window.addEventListener('resize', position);
    return () => {
      sizeObserver.disconnect();
      window.removeEventListener('resize', position);
    };
  }, [selection.anchor]);

  useLayoutEffect(() => {
    if (adding) addInput.current?.focus();
  }, [adding]);

  useLayoutEffect(() => {
    if (editingId != null) {
      renameInput.current?.focus();
      renameInput.current?.select();
    }
  }, [editingId]);

  function closeRename() {
    setEditing(null);
    setError('');
    window.requestAnimationFrame(() => renameTrigger.current?.focus({ preventScroll: true }));
  }

  function closeAdd(restoreFocus = false) {
    setAdding(false);
    setName('');
    setError('');
    if (restoreFocus) window.requestAnimationFrame(() => addTrigger.current?.focus({ preventScroll: true }));
  }

  async function saveRename() {
    if (!editing || !canRename || saving) return;
    setSaving(true);
    setError('');
    try {
      await onRename(editing.id, renameDraft);
      closeRename();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setSaving(false);
    }
  }

  async function save() {
    if (!target || saving) return;
    setSaving(true);
    setError('');
    try {
      await onChange({ firstSegment: selection.firstSegment, lastSegment: selection.lastSegment, source: selection.source, scope, target });
      dialog.current?.close();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setSaving(false);
    }
  }

  return (
    <dialog ref={dialog} className="speaker-change" aria-labelledby="speaker-change-title" onClose={() => {
      if (selection.anchor.isConnected) selection.anchor.focus({ preventScroll: true });
      onClose();
    }}
      onCancel={(event) => {
        if (saving || editing || adding) event.preventDefault();
        if (saving) return;
        if (editing) closeRename();
        if (adding) closeAdd(true);
      }}
      onClick={(event) => { if (!saving && event.target === dialog.current) dialog.current?.close(); }}>
      <form onSubmit={(event) => { event.preventDefault(); void (editing ? saveRename() : save()); }}>
        <div className="speaker-change-heading">
          <h2 id="speaker-change-title">참여자 변경</h2>
          <button className="speaker-dismiss" type="button" aria-label="닫기" disabled={saving}
            onClick={() => dialog.current?.close()}><Icon name="close" /></button>
        </div>
        <div ref={options} className="speaker-options" role="group" aria-label="기존 참여자">
          {Object.entries(speakers).map(([id, label]) => {
            const value = Number(id);
            const active = value === targetId;
            const editor = editing?.id === value ? editing : null;
            return (
              <div ref={value === selection.source ? sourceRow : undefined}
                className="speaker-option-row" key={id} data-active={active || undefined}>
                {editor ? (
                  <div className="speaker-rename-field">
                    <SpeakerAvatar id={editor.id} name={label} />
                    <input ref={renameInput} aria-label={`${label} 새 이름`} value={editor.name} maxLength={50}
                      disabled={saving} onChange={(event) => setEditing({ id: editor.id, name: event.target.value })} />
                  </div>
                ) : (
                  <button className="speaker-option" type="button" aria-pressed={active} disabled={saving || !!editing}
                    onClick={() => { setSelected(value); closeAdd(); }}>
                    <SpeakerAvatar id={value} name={label} /><span>{label}</span>
                  </button>
                )}
                <div className="speaker-option-actions">
                  <button className="speaker-dismiss speaker-name-action" type={editor ? 'submit' : 'button'}
                    aria-label={editor ? '이름 저장' : `${label} 이름 수정`} title={editor ? '이름 저장' : '이름 수정'}
                    disabled={saving || (editor ? !canRename : !!editing)}
                    onClick={editor ? undefined : (event) => {
                      renameTrigger.current = event.currentTarget;
                      closeAdd();
                      setEditing({ id: value, name: label });
                    }}>
                    <Icon name={editor ? 'check' : 'pencil'} />
                  </button>
                  {editor && <button className="speaker-dismiss" type="button" aria-label="이름 수정 취소"
                    disabled={saving} onClick={closeRename}><Icon name="close" /></button>}
                </div>
              </div>
            );
          })}
        </div>
        {adding ? (
          <div className="speaker-option-row speaker-add">
            <div className="speaker-rename-field">
              {addAvatar}
              <input ref={addInput} className="speaker-change-name" aria-label="새 참여자 이름" placeholder="새 참여자 이름"
                value={name} maxLength={50} disabled={saving} onChange={(event) => setName(event.target.value)} />
            </div>
            <button className="speaker-dismiss" type="button" aria-label="참여자 추가 취소" disabled={saving}
              onClick={() => closeAdd(true)}><Icon name="close" /></button>
          </div>
        ) : (
          <button ref={addTrigger} className="speaker-option speaker-add" type="button" disabled={saving || !!editing}
            onClick={() => { setError(''); setAdding(true); }}>
            {addAvatar}
            <span>직접 추가</span>
          </button>
        )}
        <fieldset className="speaker-scopes" disabled={saving || !!editing}>
          <legend>변경 범위</legend>
          {scopes.map(([value, label]) => <label key={value}>
            <input type="radio" name="speaker-scope" value={value} checked={scope === value} disabled={saving}
              onChange={() => setScope(value)} />{label}
          </label>)}
          {scope !== 'turn' && selection.source == null && (
            <p className="speaker-note">참여자 이름이 없는 발언에 적용합니다.</p>
          )}
        </fieldset>
        {error && <p className="media-error" role="alert">{error}</p>}
        <button className="button button-primary speaker-apply" type="submit" disabled={!target || saving || !!editing}>
          {saving ? '저장 중…' : '변경'}
        </button>
      </form>
    </dialog>
  );
}
