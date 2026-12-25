import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
  DEFAULT_MODELS,
  askStartingModel,
  builtInReason,
  chatProvider,
  detectedModels,
  effectivePrivacy,
  startingChoice,
} from './models.ts';

const BUILT_IN = { provider: 'local_builtin', model_id: 'qwen3-4b-local' };
const ORIGINAL_FETCH = globalThis.fetch;

afterEach(() => {
  globalThis.fetch = ORIGINAL_FETCH;
});

describe('chatProvider', () => {
  it('passes through supported local runtimes', () => {
    assert.equal(chatProvider('ollama'), 'ollama');
    assert.equal(chatProvider('lmstudio'), 'lmstudio');
    assert.equal(chatProvider('basalt'), 'basalt');
  });

  it('maps any other runtime to llamacpp', () => {
    for (const runtime of ['gguf', 'vllm', 'llama.cpp', 'llamacpp', '', 'OLLAMA']) {
      assert.equal(chatProvider(runtime), 'llamacpp', `runtime=${JSON.stringify(runtime)}`);
    }
  });
});

describe('DEFAULT_MODELS', () => {
  it('provides the local built-in diagnostic model', () => {
    assert.equal(DEFAULT_MODELS.length, 1);
    assert.equal(DEFAULT_MODELS[0].provider, 'local_builtin');
    assert.equal(DEFAULT_MODELS[0].model_id, 'qwen3-4b-local');
    assert.equal(DEFAULT_MODELS[0].residency, 'Local');
  });
});

describe('detectedModels', () => {
  it('returns an empty list when discovery is null or local_models is missing', () => {
    assert.deepEqual(detectedModels(null), []);
    assert.deepEqual(detectedModels({}), []);
    assert.deepEqual(detectedModels({ local_models: undefined }), []);
  });

  it('maps local models with provider, path_or_ref fallback, label, residency, and optional endpoint', () => {
    const models = detectedModels({
      local_models: [
        {
          name: 'Llama 3.2',
          source_runtime: 'ollama',
          quant: 'Q4_K_M',
          path_or_ref: 'llama3.2:latest',
          endpoint: 'http://127.0.0.1:11434',
        },
        {
          name: 'Qwen 2.5',
          source_runtime: 'gguf',
          quant: 'Q8_0',
          path_or_ref: '',
          endpoint: null,
        },
      ],
    });

    assert.deepEqual(models, [
      {
        provider: 'ollama',
        model_id: 'llama3.2:latest',
        label: 'Llama 3.2 (ollama, Q4_K_M)',
        residency: 'Local',
        endpoint: 'http://127.0.0.1:11434',
      },
      {
        provider: 'llamacpp',
        model_id: 'Qwen 2.5',
        label: 'Qwen 2.5 (gguf, Q8_0)',
        residency: 'Local',
        endpoint: undefined,
      },
    ]);
  });
});

describe('startingChoice', () => {
  const discoveryWithLocal = {
    local_models: [
      { name: 'Local One', source_runtime: 'lmstudio', quant: 'Q4_K_M', path_or_ref: 'local-one' },
    ],
  };

  it('always falls back to local_builtin when the gateway fails, even if local models exist', () => {
    assert.deepEqual(startingChoice(discoveryWithLocal, 'failed'), BUILT_IN);
  });

  it('uses the gateway starting model mapped through chatProvider when present', () => {
    assert.deepEqual(
      startingChoice(discoveryWithLocal, { model: { source_runtime: 'basalt', model_id: 'm1' } }),
      { provider: 'basalt', model_id: 'm1' },
    );
    assert.deepEqual(
      startingChoice(discoveryWithLocal, { model: { source_runtime: 'gguf', model_id: '/models/a.gguf' } }),
      { provider: 'llamacpp', model_id: '/models/a.gguf' },
    );
  });

  it('uses local_builtin when the gateway explicitly returns model: null', () => {
    assert.deepEqual(startingChoice(discoveryWithLocal, { model: null }), BUILT_IN);
    assert.deepEqual(
      startingChoice(discoveryWithLocal, { model: null, local_models: true, changed_only: false }),
      BUILT_IN,
    );
  });

  it('uses the first discovered local model when the route is absent, or local_builtin if none exist', () => {
    assert.deepEqual(startingChoice(discoveryWithLocal, 'absent'), {
      provider: 'lmstudio',
      model_id: 'local-one',
    });
    assert.deepEqual(
      startingChoice(
        { local_models: [{ name: 'Fallback Name', source_runtime: 'vllm', quant: 'FP16', path_or_ref: '' }] },
        'absent',
      ),
      { provider: 'llamacpp', model_id: 'Fallback Name' },
    );
    assert.deepEqual(startingChoice({ local_models: [] }, 'absent'), BUILT_IN);
    assert.deepEqual(startingChoice({}, 'absent'), BUILT_IN);
  });
});

describe('builtInReason', () => {
  it('returns the reason only when model is null, local_models is true, and changed_only is boolean', () => {
    const msg = "Using the built-in model: the models found can't be used here as the starting model.";
    assert.equal(builtInReason({ model: null, local_models: true, changed_only: true }), msg);
    assert.equal(builtInReason({ model: null, local_models: true, changed_only: false }), msg);
  });

  it('returns null for absent, failed, non-null model, local_models !== true, or non-boolean changed_only', () => {
    assert.equal(builtInReason('absent'), null);
    assert.equal(builtInReason('failed'), null);
    assert.equal(
      builtInReason({
        model: { source_runtime: 'ollama', model_id: 'm1' },
        local_models: true,
        changed_only: true,
      }),
      null,
    );
    assert.equal(builtInReason({ model: null, local_models: false, changed_only: true }), null);
    assert.equal(builtInReason({ model: null, changed_only: true }), null);
    assert.equal(builtInReason({ model: null, local_models: true }), null);
    assert.equal(builtInReason({ model: null, local_models: true, changed_only: 'yes' }), null);
  });
});

describe('effectivePrivacy', () => {
  it('picks the stricter level across local_only < fleet < self_hosted < api_ok', () => {
    assert.deepEqual(effectivePrivacy('api_ok', 'self_hosted'), {
      level: 'self_hosted',
      name: 'My own computers',
    });
    assert.deepEqual(effectivePrivacy('self_hosted', 'fleet'), {
      level: 'fleet',
      name: 'Linked devices: this computer until devices can be linked',
    });
    assert.deepEqual(effectivePrivacy('fleet', 'local_only'), {
      level: 'local_only',
      name: 'Local Only',
    });
    assert.deepEqual(effectivePrivacy('local_only', 'api_ok'), {
      level: 'local_only',
      name: 'Local Only',
    });
    assert.deepEqual(effectivePrivacy('api_ok', 'api_ok'), {
      level: 'api_ok',
      name: 'API allowed',
    });
  });

  it('uses chosen when chat privacy is null or undefined', () => {
    assert.deepEqual(effectivePrivacy('api_ok', null), { level: 'api_ok', name: 'API allowed' });
    assert.deepEqual(effectivePrivacy('fleet', undefined), { level: 'fleet', name: 'Linked devices: this computer until devices can be linked' });
  });

  it('fails closed to local_only for unknown privacy strings', () => {
    assert.deepEqual(effectivePrivacy('unknown', 'api_ok'), {
      level: 'local_only',
      name: 'Local Only',
    });
    assert.deepEqual(effectivePrivacy('api_ok', 'mystery'), {
      level: 'local_only',
      name: 'Privacy unknown',
    });
    assert.deepEqual(effectivePrivacy('mystery', null), {
      level: 'local_only',
      name: 'Local Only',
    });
  });
});

describe('askStartingModel', () => {
  it('returns absent on 404', async () => {
    globalThis.fetch = async (url, init) => {
      assert.equal(url, '/api/model-picker/starting-model');
      assert.ok(init?.signal instanceof AbortSignal);
      return new Response('', { status: 404 });
    };
    assert.equal(await askStartingModel(), 'absent');
  });

  it('returns failed on non-ok HTTP statuses such as 500 and 403', async () => {
    globalThis.fetch = async () => new Response('err', { status: 500 });
    assert.equal(await askStartingModel(), 'failed');

    globalThis.fetch = async () => new Response('forbidden', { status: 403 });
    assert.equal(await askStartingModel(), 'failed');
  });

  it('returns failed when fetch throws', async () => {
    globalThis.fetch = async () => {
      throw new TypeError('network down');
    };
    assert.equal(await askStartingModel(), 'failed');
  });

  it('returns failed on malformed JSON or non-string model fields', async () => {
    globalThis.fetch = async () => new Response('{not-json', { status: 200 });
    assert.equal(await askStartingModel(), 'failed');

    globalThis.fetch = async () => Response.json({ model: { source_runtime: 123, model_id: 'm1' } });
    assert.equal(await askStartingModel(), 'failed');

    globalThis.fetch = async () => Response.json({ model: { source_runtime: 'ollama', model_id: null } });
    assert.equal(await askStartingModel(), 'failed');

    globalThis.fetch = async () => Response.json({});
    assert.equal(await askStartingModel(), 'failed');
  });

  it('returns the model when the response has valid string fields', async () => {
    globalThis.fetch = async () =>
      Response.json({ model: { source_runtime: 'ollama', model_id: 'llama3.2:latest' } });
    assert.deepEqual(await askStartingModel(), {
      model: { source_runtime: 'ollama', model_id: 'llama3.2:latest' },
    });
  });

  it('preserves local_models and changed_only when model is null', async () => {
    globalThis.fetch = async () =>
      Response.json({ model: null, local_models: true, changed_only: true });
    assert.deepEqual(await askStartingModel(), {
      model: null,
      local_models: true,
      changed_only: true,
    });
  });
});
