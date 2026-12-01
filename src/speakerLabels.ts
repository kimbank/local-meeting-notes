export type SpeakerLabels = { speakers: Record<number, string>; assignments: Record<number, number>; linked_segments?: number[] };
export type Diarization = {
  status: 'queued' | 'running' | 'ready' | 'failed' | null;
  error: string | null;
  needsReview: boolean;
  labels: SpeakerLabels;
};

export function speakersBusy(result: Diarization) {
  return result.status === 'queued' || result.status === 'running';
}
