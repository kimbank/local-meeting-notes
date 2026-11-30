import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const project = fileURLToPath(new URL('../', import.meta.url));
const [transcriptPack = join(project, '.local/model-pack'), speakerPack = join(project, '.local/speaker-model-pack')] = process.argv.slice(2);
const packs = [
  { source: resolve(transcriptPack), folder: 'model-pack', names: ['ggml-large-v3-turbo-q5_0.bin'] },
  { source: resolve(speakerPack), folder: 'speaker-model-pack', names: ['segmentation.onnx', 'embedding.onnx'] },
];
const baseConfig = JSON.parse(await readFile(join(project, 'src-tauri/tauri.conf.json'), 'utf8'));
const resources = Object.fromEntries(baseConfig.bundle.resources.map((path) => [path, path]));

const staging = await mkdtemp(join(tmpdir(), 'sotes-manifests-'));
try {
  for (const { source, folder, names } of packs) {
    const manifest = JSON.parse(await readFile(join(source, 'manifest.json'), 'utf8'));
    if (manifest.version !== 1) throw new Error('지원하지 않는 모델 팩 버전입니다. ' + source);
    const sha256 = {};
    for (const name of names) {
      const path = join(source, name);
      const metadata = await stat(path);
      if (!metadata.isFile() || metadata.size === 0) throw new Error('비어 있거나 올바르지 않은 모델 파일입니다. ' + path);
      const hash = createHash('sha256');
      for await (const chunk of createReadStream(path)) hash.update(chunk);
      const digest = hash.digest('hex');
      if (digest !== manifest.sha256?.[name]?.toLowerCase()) throw new Error('SHA-256 체크섬이 일치하지 않습니다. ' + path);
      sha256[name] = digest;
      resources[path] = `offline-models/${folder}/${name}`;
    }
    const manifestPath = join(staging, folder + '.json');
    await writeFile(manifestPath, JSON.stringify({ version: 1, sha256 }, null, 2) + '\n');
    resources[manifestPath] = `offline-models/${folder}/manifest.json`;
  }
  const options = { cwd: project, stdio: 'inherit' };
  execFileSync(process.execPath, ['scripts/prepare-runtime.mjs', '--check'], options);
  execFileSync('npm', ['run', 'tauri', '--', 'build', '--bundles', 'app', '--config', JSON.stringify({ bundle: { resources } })], options);
} finally {
  await rm(staging, { recursive: true, force: true });
}
