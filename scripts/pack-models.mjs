import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

const [directory, option] = process.argv.slice(2);
if (!directory || (option && option !== '--speakers')) throw new Error('사용법: npm run pack:models -- <모델 파일 폴더> [--speakers]');

const sha256 = {};
const models = option === '--speakers'
  ? ['segmentation.onnx', 'embedding.onnx']
  : ['ggml-large-v3-turbo-q5_0.bin'];

for (const model of models) {
  const hash = createHash('sha256');
  let bytes = 0;
  for await (const block of createReadStream(join(directory, model))) {
    hash.update(block);
    bytes += block.length;
  }
  if (!bytes) throw new Error(model + ' 파일이 비어 있습니다.');
  sha256[model] = hash.digest('hex');
}

const manifest = join(directory, 'manifest.json');
const draft = manifest + '.' + process.pid + '.tmp';
await writeFile(draft, JSON.stringify({ version: 1, sha256 }, null, 2) + '\n', { flag: 'wx' });
await rename(draft, manifest);
console.log(manifest);
