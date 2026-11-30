import { execFileSync } from 'node:child_process';
import { copyFile, chmod, mkdir, stat } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const input = process.argv[2];
if (!input) throw new Error('사용법: npm run prepare:runtime -- <엔진 파일 폴더>');

const destination = fileURLToPath(new URL('../src-tauri/runtime/', import.meta.url));
const source = input === '--check' ? destination : input;
const names = ['ffmpeg', 'whisper-cli', 'sherpa-onnx-offline-speaker-diarization'];

for (const name of names) {
  const path = join(source, name);
  if (!(await stat(path)).isFile()) throw new Error(name + ' 실행 파일이 필요합니다.');
  execFileSync('lipo', ['-verify_arch', 'arm64', path], { stdio: 'inherit' });
  const libraries = execFileSync('otool', ['-L', path], { encoding: 'utf8' }).split('\n').slice(1);
  if (libraries.some((line) => {
    const library = line.trim();
    return library && !library.startsWith('/usr/lib/') && !library.startsWith('/System/Library/');
  })) throw new Error(name + '에 별도 동적 라이브러리 의존성이 있습니다. 독립 실행 빌드를 사용하세요.');
}

if (input !== '--check') {
  await mkdir(destination, { recursive: true });
  for (const name of names) {
    const target = join(destination, name);
    await copyFile(join(source, name), target);
    await chmod(target, 0o755);
  }
}
