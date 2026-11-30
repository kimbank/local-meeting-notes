import { execFileSync } from 'node:child_process';
import { copyFile, chmod, mkdir, readFile, stat } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const input = process.argv[2];
if (!input) throw new Error('사용법: npm run prepare:runtime -- <엔진 파일 폴더>');

const destination = fileURLToPath(new URL('../src-tauri/runtime/', import.meta.url));
const source = input === '--check' ? destination : input;
const names = ['ffmpeg', 'whisper-cli', 'sherpa-onnx-offline-speaker-diarization'];
const configUrl = new URL('../src-tauri/tauri.conf.json', import.meta.url);
const config = JSON.parse(await readFile(configUrl, 'utf8'));
const minimumMacOS = config.bundle.macOS.minimumSystemVersion;

function isNewerVersion(version, target) {
  const components = version.split('.').map(Number);
  const targetComponents = target.split('.').map(Number);
  for (let index = 0; index < 3; index += 1) {
    const difference = (components[index] ?? 0) - (targetComponents[index] ?? 0);
    if (difference !== 0) return difference > 0;
  }
  return false;
}

for (const name of names) {
  const path = join(source, name);
  if (!(await stat(path)).isFile()) throw new Error(name + ' 실행 파일이 필요합니다.');
  execFileSync('lipo', ['-verify_arch', 'arm64', path], { stdio: 'inherit' });
  const build = execFileSync('vtool', ['-arch', 'arm64', '-show-build', path], { encoding: 'utf8' });
  const target = build.match(/^\s*minos\s+(\d+(?:\.\d+){1,2})\s*$/m)?.[1];
  if (!target || !/^\s*platform\s+MACOS\s*$/m.test(build)) {
    throw new Error(name + '의 macOS 빌드 대상을 확인할 수 없습니다.');
  }
  if (isNewerVersion(target, minimumMacOS)) {
    throw new Error(`${name}의 최소 macOS 버전 ${target}이 앱의 지원 하한 ${minimumMacOS}보다 높습니다.`);
  }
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
