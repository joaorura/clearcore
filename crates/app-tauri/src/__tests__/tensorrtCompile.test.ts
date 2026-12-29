import { describe, it, expect } from 'vitest';
import fs from 'fs';
import os from 'os';
import path from 'path';

// eslint-disable-next-line @typescript-eslint/no-require-imports
const trt = require('../../electron/tensorrt-compile.cjs');

describe('tensorrt-compile', () => {
  it('derives LD_LIBRARY_PATH from <root>/bin/trtexec and keeps the existing one', () => {
    const env = trt.trtexecEnv('/x/TensorRT/bin/trtexec', { LD_LIBRARY_PATH: '/old' });
    expect(env.LD_LIBRARY_PATH).toBe('/x/TensorRT/lib:/old');
    expect(trt.trtexecEnv('/x/TensorRT/bin/trtexec', {}).LD_LIBRARY_PATH).toBe('/x/TensorRT/lib');
  });

  it('resolves models from the repo root / resourcesPath, not process.cwd()', () => {
    const cands = trt.statefulModelCandidates({ appDir: '/repo/crates/app-tauri/electron', resourcesPath: '/opt/clearcore/resources', homeDir: '/h' });
    expect(cands[0]).toBe('/repo/models/stateful');
    expect(cands).toContain('/opt/clearcore/resources/models/stateful');
    const found = trt.findStatefulModelsDir(cands, (p: string) => p === '/opt/clearcore/resources/models/stateful/enc.onnx');
    expect(found).toBe('/opt/clearcore/resources/models/stateful');
  });

  it('returns an error when no model is found', () => {
    const exec = () => { throw new Error('must not run'); };
    const r = trt.compileTensorrtModels({ trtexecPath: 'trtexec', modelsDir: null, exec });
    expect(r.success).toBe(false);
    expect(r.error).toMatch(/No stateful ONNX models/);
    const empty = fs.mkdtempSync(path.join(os.tmpdir(), 'trt-'));
    const r2 = trt.compileTensorrtModels({ trtexecPath: 'trtexec', modelsDir: empty, exec });
    expect(r2.success).toBe(false);
  });

  it('fails with stderr summary when trtexec fails, passes env to exec', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'trt-'));
    fs.writeFileSync(path.join(dir, 'enc.onnx'), '');
    let seenEnv: Record<string, string> | undefined;
    const exec = (_cmd: string, opts: { env: Record<string, string> }) => {
      seenEnv = opts.env;
      const e = Object.assign(new Error('Command failed'), { status: 127, stderr: 'libnvonnxparser.so.11: cannot open shared object file' });
      throw e;
    };
    const r = trt.compileTensorrtModels({ trtexecPath: '/t/bin/trtexec', modelsDir: dir, exec, env: {} });
    expect(seenEnv?.LD_LIBRARY_PATH).toBe('/t/lib');
    expect(r.success).toBe(false);
    expect(r.error).toMatch(/rc=127.*libnvonnxparser/);
  });

  it('succeeds only when engines were produced', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'trt-'));
    fs.writeFileSync(path.join(dir, 'enc.onnx'), '');
    const r = trt.compileTensorrtModels({ trtexecPath: 'trtexec', modelsDir: dir, exec: () => Buffer.from('') });
    expect(r.success).toBe(true);
    expect(r.engines).toEqual([path.join(dir, 'tensorrt', 'enc.engine')]);
  });

  it('detects compiled engines under <stateful>/tensorrt only when all three exist', () => {
    const cands = trt.statefulModelCandidates({ appDir: '/repo/crates/app-tauri/electron', resourcesPath: '/res', homeDir: '/h' });
    const all = new Set(['enc', 'df_dec', 'erb_dec'].map((m) => `/res/models/stateful/tensorrt/${m}.engine`));
    expect(trt.findCompiledEnginesDir(cands, (p: string) => all.has(p))).toBe('/res/models/stateful/tensorrt');
    all.delete('/res/models/stateful/tensorrt/erb_dec.engine');
    expect(trt.findCompiledEnginesDir(cands, (p: string) => all.has(p))).toBeNull();
  });
});
