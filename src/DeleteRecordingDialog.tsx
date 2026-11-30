import { useLayoutEffect, useRef } from 'react';

export default function DeleteRecordingDialog({ title, error, deleting, onCancel, onDelete }: {
  title: string;
  error: string;
  deleting: boolean;
  onCancel: () => void;
  onDelete: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => { dialog.current?.showModal(); }, []);

  return (
    <dialog ref={dialog} className="delete-dialog" aria-labelledby="delete-title"
      aria-describedby="delete-description" onClose={onCancel}
      onCancel={(event) => { if (deleting) event.preventDefault(); }}>
      <h2 id="delete-title">녹음을 삭제할까요?</h2>
      <p id="delete-description"><strong>{title}</strong>의 음성 파일과 전사문을 삭제합니다. 진행 중인 작업은 먼저 중단합니다. 삭제 후 복구할 수 없습니다.</p>
      {error && <p className="media-error" role="alert">{error}</p>}
      <div className="delete-actions">
        <button type="button" className="button button-outline" disabled={deleting}
          onClick={() => dialog.current?.close()}>취소</button>
        <button type="button" className="button button-danger" disabled={deleting} onClick={onDelete}>
          {deleting ? '삭제 중…' : '삭제'}
        </button>
      </div>
    </dialog>
  );
}
