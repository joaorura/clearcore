'use strict';
// Compilacao dos modelos stateful ONNX para engines TensorRT via trtexec.
// Logica pura (exec injetavel), testada em src/__tests__/tensorrtCompile.test.ts.

const fs = require('fs');
const os = require('os');
const path = require('path');

const STATEFUL_MODELS = ['enc', 'df_dec', 'erb_dec'];

function trtexecCandidates(homeDir = os.homedir()) {
  return [
    path.join(homeDir, 'opt', 'TensorRT-11.3.0.99', 'bin', 'trtexec'),
    '/opt/tensorrt/bin/trtexec',
    '/usr/local/tensorrt/bin/trtexec',
    '/usr/bin/trtexec',
  ];
}

function findTrtexec(candidates = trtexecCandidates(), exists = fs.existsSync) {
  return candidates.find((c) => exists(c)) || 'trtexec';
}

// trtexec do tarball nao tem RPATH: as libs ficam em <raiz>/lib, raiz = bin/..
function trtexecEnv(trtexecPath, baseEnv = process.env) {
  const env = { ...baseEnv };
  if (!path.isAbsolute(trtexecPath)) return env;
  const libDir = path.join(path.dirname(path.dirname(trtexecPath)), 'lib');
  env.LD_LIBRARY_PATH = baseEnv.LD_LIBRARY_PATH ? `${libDir}:${baseEnv.LD_LIBRARY_PATH}` : libDir;
  return env;
}

// Mesmos locais que o resto do main.cjs usa para achar models/ (raiz do repo em
// dev, process.resourcesPath empacotado, instalacoes de sistema).
function statefulModelCandidates({ appDir, resourcesPath, homeDir = os.homedir() }) {
  const repoRoot = path.resolve(appDir, '..', '..', '..');
  return [
    path.join(repoRoot, 'models', 'stateful'),
    resourcesPath ? path.join(resourcesPath, 'models', 'stateful') : null,
    path.join(repoRoot, 'resources', 'models', 'stateful'),
    '/opt/clearcore/models/stateful',
    '/opt/clearcore/resources/models/stateful',
    '/usr/share/clearcore/models/stateful',
    path.join(homeDir, '.local', 'share', 'clearcore', 'models', 'stateful'),
  ].filter(Boolean);
}

function findStatefulModelsDir(candidates, exists = fs.existsSync) {
  return candidates.find((d) => STATEFUL_MODELS.some((m) => exists(path.join(d, `${m}.onnx`)))) || null;
}

// Engines ficam em <models/stateful>/tensorrt (onde compileTensorrtModels grava).
// Retorna a pasta de engines completa (enc/df_dec/erb_dec) ou null.
function findCompiledEnginesDir(candidates, exists = fs.existsSync) {
  for (const d of candidates) {
    const edir = path.join(d, 'tensorrt');
    if (STATEFUL_MODELS.every((m) => exists(path.join(edir, `${m}.engine`)))) return edir;
  }
  return null;
}

function summarizeStderr(err) {
  const raw = (err && (err.stderr || err.stdout)) ? String(err.stderr || err.stdout) : '';
  const lines = raw.split('\n').map((l) => l.trim()).filter(Boolean);
  const tail = lines.slice(-5).join(' | ');
  return (tail || (err && err.message) || 'unknown error').slice(0, 600);
}

function compileTensorrtModels({ trtexecPath, modelsDir, outDir, exec, env = process.env, timeout = 120000 }) {
  if (!modelsDir) {
    return { success: false, compiled: false, error: 'No stateful ONNX models found (enc/df_dec/erb_dec.onnx); TensorRT compilation skipped.' };
  }
  const target = outDir || path.join(modelsDir, 'tensorrt');
  const childEnv = trtexecEnv(trtexecPath, env);
  const engines = [];
  const failures = [];
  for (const m of STATEFUL_MODELS) {
    const onnx = path.join(modelsDir, `${m}.onnx`);
    if (!fs.existsSync(onnx)) continue;
    fs.mkdirSync(target, { recursive: true });
    const engine = path.join(target, `${m}.engine`);
    try {
      exec(`"${trtexecPath}" --onnx="${onnx}" --saveEngine="${engine}"`, { timeout, env: childEnv, stdio: 'pipe' });
      engines.push(engine);
    } catch (err) {
      const rc = err && err.status != null ? ` (rc=${err.status})` : '';
      failures.push(`${m}${rc}: ${summarizeStderr(err)}`);
    }
  }
  if (engines.length === 0 && failures.length === 0) {
    return { success: false, compiled: false, error: `No stateful ONNX models found in ${modelsDir}.` };
  }
  if (failures.length > 0) {
    return { success: false, compiled: false, engines, error: `trtexec failed for ${failures.join('; ')}` };
  }
  return { success: true, compiled: true, engines, outDir: target };
}

module.exports = {
  STATEFUL_MODELS,
  trtexecCandidates,
  findTrtexec,
  trtexecEnv,
  statefulModelCandidates,
  findStatefulModelsDir,
  findCompiledEnginesDir,
  compileTensorrtModels,
};
