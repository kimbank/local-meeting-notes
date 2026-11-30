const standaloneFillers = new Set([
  '아', '어', '음', '으', '엄', '흠', '오',
  '아아', '어어', '음음', '으음', '아음',
]);

type LiveTranscriptSegment = { id: number; start: number; end: number; text: string };

export function groupLiveTranscript(segments: LiveTranscriptSegment[]) {
  const paragraphs: LiveTranscriptSegment[][] = [];
  let paragraph: LiveTranscriptSegment[] = [];
  let length = 0;

  for (const segment of segments) {
    const previous = paragraph.at(-1);
    if (previous) {
      const elapsed = previous.end - paragraph[0].start;
      const sentenceEnded = /(?:[!?。！？]|(?<!\.)\.)["”’)]*$/u.test(previous.text.trimEnd());
      const shouldBreak = segment.start - previous.end >= 1.25
        || elapsed >= 20
        || length >= 170
        || (sentenceEnded && (elapsed >= 8 || length >= 80));
      if (shouldBreak) {
        paragraphs.push(paragraph);
        paragraph = [];
        length = 0;
      }
    }
    paragraph.push(segment);
    length += segment.text.length + 1;
  }
  if (paragraph.length) paragraphs.push(paragraph);
  return paragraphs;
}

export function isFillerOnly(text: string) {
  const words = text.normalize('NFC').split(/[\s,.!?…·、。！？~]+/u).filter(Boolean);
  return words.length > 0 && words.every((word) => standaloneFillers.has(word));
}

export function formatTranscriptTurn(texts: string[]) {
  const pauses = texts.join(' ').match(/\.{3,}|…+/gu);
  if (!pauses || pauses.length < 2) return texts;
  return texts.map((text, index) => {
    const joined = text.replace(/([가-힣])[ \t]*(?:\.{3,}|…+)[ \t]*(?=[가-힣A-Za-z])/gu, '$1 ');
    if (index === texts.length - 1) return joined;
    return joined.replace(/([가-힣A-Za-z])(?:[ \t]*(?:\.{3,}|…+))+[ \t]*$/u, '$1');
  });
}

type TranscriptTextSegment = { id: number; text: string; displayText: string };

export function joinTranscriptText(segments: TranscriptTextSegment[]) {
  return segments.map((segment) => segment.displayText).join(' ');
}

export function alignTranscriptEdit(
  turn: { startSegment: { id: number; text: string }; segments: TranscriptTextSegment[] },
  input: string,
) {
  const { startSegment, segments } = turn;
  const sources = startSegment.id === segments[0].id
    ? segments : [{ ...startSegment, displayText: '' }, ...segments];
  const text = input.trim();
  const before = sources.flatMap((segment, source) =>
    [...segment.displayText.matchAll(/\S+/gu)].map(([word]) => ({ word, source })));
  const after = [...text.matchAll(/\S+/gu)];
  const pieces: string[] = Array(sources.length).fill('');

  // Match unchanged words in order to keep edits close to the original seek points.
  // Without reliable matches, the edited text belongs to the timestamp at the start of the turn.
  if (sources.length === 1 || before.length * after.length > 250_000 || !before.length || !after.length) {
    pieces[0] = text;
  } else {
    const stride = after.length + 1;
    const matches = new Uint32Array((before.length + 1) * stride);
    for (let i = before.length - 1; i >= 0; i--) {
      for (let j = after.length - 1; j >= 0; j--) {
        const index = i * stride + j;
        matches[index] = before[i].word === after[j][0]
          ? 1 + matches[index + stride + 1]
          : Math.max(matches[index + stride], matches[index + 1]);
      }
    }
    let i = 0;
    let j = 0;
    const anchors: { before: number; after: number }[] = [];
    while (i < before.length && j < after.length && matches[i * stride + j]) {
      if (before[i].word === after[j][0]) {
        anchors.push({ before: i++, after: j++ });
      } else if (matches[(i + 1) * stride + j] >= matches[i * stride + j + 1]) {
        i++;
      } else {
        j++;
      }
    }

    if (!anchors.length) {
      pieces[0] = text;
    } else {
      let cursor = 0;
      let source = 0;
      let end = 0;
      for (let index = 0; index < after.length; index++) {
        while (cursor + 1 < anchors.length && anchors[cursor].after < index) cursor++;
        const next = anchors[cursor];
        const previous = cursor > 0 ? anchors[cursor - 1] : undefined;
        let targetWord = next.before + index - next.after;
        if (previous && index < next.after) {
          const fraction = (index - previous.after) / (next.after - previous.after);
          targetWord = Math.round(previous.before + fraction * (next.before - previous.before));
        }
        const word = after[index];
        const start = word.index;
        const separator = text.slice(end, start);
        const target = before[Math.max(0, Math.min(before.length - 1, targetWord))].source;
        // Split only at a single space, which reading mode puts back between source segments.
        if (index === 0 || separator === ' ') source = target;
        pieces[source] += (pieces[source] ? separator : '') + word[0];
        end = start + word[0].length;
      }
    }
  }

  return sources.map((segment, index) => ({
    id: segment.id,
    original: segment.text,
    text: pieces[index],
  }));
}
