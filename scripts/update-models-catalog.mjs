#!/usr/bin/env node
// update-models-catalog.mjs — refreshes `crates/oracle/data/builtin_catalog.json.gz`
// directly from the live `https://models.dev/api.json` v2 registry.
//
// Keeps all providers compatible with O-Machine's four wire protocols, strips deprecated
// models and verbose prose fields, sorts keys deterministically, and compresses with gzip -9.
// Zero external dependencies; Node >= 18.
import { mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { gzipSync } from 'node:zlib';

const MODELS_DEV_URL = process.env.MODELS_DEV_URL ?? 'https://models.dev/api.json';
const OUTPUT_REL = 'crates/oracle/data/builtin_catalog.json.gz';

const SUPPORTED_NPMS = new Set([
  '@ai-sdk/openai',
  '@ai-sdk/anthropic',
  '@ai-sdk/google',
  '@openrouter/ai-sdk-provider',
  '@ai-sdk/xai',
  '@ai-sdk/groq',
  '@ai-sdk/mistral',
  '@ai-sdk/togetherai',
  '@ai-sdk/deepinfra',
  '@ai-sdk/cerebras',
  '@ai-sdk/perplexity',
  '@ai-sdk/openai-compatible',
  '',
]);

const COST_KEYS = ['input', 'output', 'reasoning', 'cache_read', 'cache_write'];
const MODEL_KEYS = ['reasoning', 'tool_call', 'interleaved', 'modalities', 'limit'];

function slimCatalog(raw) {
  const providers = {};
  let modelCount = 0;

  for (const pid of Object.keys(raw).sort()) {
    const entry = raw[pid];
    if (!entry || typeof entry !== 'object') continue;
    const npm = typeof entry.npm === 'string' ? entry.npm.trim() : '';
    const api = typeof entry.api === 'string' ? entry.api.trim() : '';
    if (!SUPPORTED_NPMS.has(npm)) continue;
    if ((npm === '@ai-sdk/openai-compatible' || npm === '') && !api) continue;

    const rawModels = entry.models && typeof entry.models === 'object' ? entry.models : {};
    const models = {};
    for (const mid of Object.keys(rawModels).sort()) {
      const m = rawModels[mid];
      if (!m || typeof m !== 'object' || m.status === 'deprecated') continue;
      const slim = { id: typeof m.id === 'string' && m.id ? m.id : mid };
      for (const k of MODEL_KEYS) {
        if (m[k] !== undefined && m[k] !== null) slim[k] = m[k];
      }
      if (m.cost && typeof m.cost === 'object') {
        const cost = {};
        for (const ck of COST_KEYS) {
          if (typeof m.cost[ck] === 'number' && Number.isFinite(m.cost[ck])) {
            cost[ck] = m.cost[ck];
          }
        }
        if (Object.keys(cost).length > 0) slim.cost = cost;
      }
      models[mid] = slim;
      modelCount += 1;
    }

    const outProvider = {
      id: typeof entry.id === 'string' && entry.id ? entry.id : pid,
      name: typeof entry.name === 'string' && entry.name ? entry.name : pid,
    };
    if (npm) outProvider.npm = npm;
    if (api) outProvider.api = api;
    if (Array.isArray(entry.env) && entry.env.length > 0) outProvider.env = entry.env;
    outProvider.models = models;
    providers[pid] = outProvider;
  }

  return { providers, providerCount: Object.keys(providers).length, modelCount };
}

async function main() {
  const repoRoot = path.resolve(process.argv[2] ?? '.');
  const resp = await fetch(MODELS_DEV_URL, {
    headers: { accept: 'application/json', 'user-agent': 'o-machine-catalog-sync/1.0' },
  });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status} fetching ${MODELS_DEV_URL}`);
  }
  const raw = await resp.json();
  const { providers, providerCount, modelCount } = slimCatalog(raw);
  const jsonBytes = Buffer.from(JSON.stringify(providers), 'utf8');
  const gzBytes = gzipSync(jsonBytes, { level: 9 });

  const outPath = path.join(repoRoot, OUTPUT_REL);
  await mkdir(path.dirname(outPath), { recursive: true });
  await writeFile(outPath, gzBytes);

  console.log(
    `update-models-catalog: wrote ${OUTPUT_REL} (${providerCount} providers, ${modelCount} active models, ` +
      `${(jsonBytes.length / 1024).toFixed(1)} KiB raw -> ${(gzBytes.length / 1024).toFixed(1)} KiB gzip)`
  );
}

main().catch((err) => {
  console.error(`update-models-catalog: fatal ${err.message}`);
  process.exit(1);
});
