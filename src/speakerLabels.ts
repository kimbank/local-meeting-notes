export type SpeakerLabels = { speakers: Record<number, string>; assignments: Record<number, number>; linked_segments?: number[]; fallback_speaker?: number; manually_edited?: boolean };
export type Diarization = {
  status: 'queued' | 'running' | 'ready' | 'failed' | null;
  error: string | null;
  labels: SpeakerLabels;
};

export function speakersBusy(result: Diarization) {
  return result.status === 'queued' || result.status === 'running';
}

const maxAutoSpeakers = 16;

export function speakerLabelsNeedReview(result: Diarization) {
  const { manually_edited, speakers, fallback_speaker } = result.labels;
  const analyzedCount = Object.keys(speakers).length - Number(fallback_speaker != null && fallback_speaker in speakers);
  return !manually_edited && analyzedCount > maxAutoSpeakers;
}
