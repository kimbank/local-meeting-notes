const paths = {
  settings: 'M10 4h4l.5 2.5 2 .9 2.2-1.2 2 3.5-1.9 1.6v1.4l1.9 1.6-2 3.5-2.2-1.2-2 .9L14 20h-4l-.5-2.5-2-.9-2.2 1.2-2-3.5 1.9-1.6v-1.4L3.3 9.7l2-3.5 2.2 1.2 2-.9z M14.5 12a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0z',
  waveform: 'M4 10v4 M8 7v10 M12 4v16 M16 7v10 M20 10v4',
  search: 'M15.5 15.5 20 20 M17 11a6 6 0 1 1-12 0 6 6 0 0 1 12 0Z',
  import: 'M12 4v11 M8.5 11.5 12 15l3.5-3.5 M5 15v3a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-3',
  microphone: 'M9 6.5a3 3 0 0 1 6 0v5a3 3 0 1 1-6 0Z M6 11.5a6 6 0 0 0 12 0 M12 17.5V21',
  play: 'm9 5 10 7-10 7Z',
  pause: 'M9 6v12 M15 6v12',
  stop: 'M7 7h10v10H7z',
  chevron: 'm7 10 5 5 5-5',
  plus: 'M12 5v14M5 12h14',
  file: 'M13 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V9z M13 3v6h6 M8.5 15h1.5l1.5-2 1.5 4 1.5-2H16',
  copy: 'M8 8h11a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2z M16 4H6a2 2 0 0 0-2 2v10',
  summary: 'M9 5h11 M9 12h11 M9 19h11 M4 5h.01 M4 12h.01 M4 19h.01',
  close: 'm6 6 12 12M18 6 6 18',
  check: 'm5 12 4 4L19 6',
  pencil: 'm14.5 5.5 4 4 M4 20l1-4L16.5 4.5a2.83 2.83 0 0 1 4 4L9 20z',
  note: 'M13 21H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8l-7 8v-5a3 3 0 0 1 3-3h4 M8 8h8 M8 12h4',
  pin: 'M9 5h6l-1 4 3 4H7l3-4-1-4Z M12 13v5',
  retry: 'M20 10a8 8 0 1 0-.8 6 M20 5v5h-5',
  resize: 'M4 6 18 20 M4 11 13 20 M4 16 8 20',
  trash: 'M4 7h16 M9 7V4h6v3 M6 7l1 13h10l1-13 M10 10v7 M14 10v7',
} as const;

export default function Icon({ name }: { name: keyof typeof paths }) {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" aria-hidden="true" focusable="false"
      fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round" strokeLinejoin="round">
      <path d={paths[name]} fill={name === 'play' ? 'currentColor' : undefined} />
    </svg>
  );
}
