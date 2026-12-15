import { describe, it, expect, vi } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { NoiseModelCard, noiseModelOffered } from '../NoiseModelCard';
import { isolationToggleAvailable } from '../VoiceProfileCard';
import { I18nProvider } from '../i18n';
import { ptBR } from '../i18n/locales/pt-BR';
import { enUS } from '../i18n/locales/en-US';
import { getNoiseModel, invokeBridge, setNoiseModel } from '../bridge';
import { isNoiseModel } from '../types';

describe('Noise model choice (isolation v7 / DeepFilterNet3)', () => {
  it('offers both models, translated, with the isolation selected by default', () => {
    expect(ptBR.noiseModel.isolationLabel).toBe('Isolamento de voz v7');
    expect(ptBR.noiseModel.dfn3Label).toBe('DeepFilterNet3 original');
    expect(enUS.noiseModel.dfn3Label).toContain('DeepFilterNet3');
    expect(ptBR.noiseModel.dfn3Description).toContain('Não precisa de cadastro');

    const html = renderToStaticMarkup(
      <I18nProvider>
        <NoiseModelCard />
      </I18nProvider>,
    );
    expect(html).toContain('noise-model-option-isolation-v7');
    expect(html).toContain('noise-model-option-dfn3');
    expect(html).toContain('Isolamento de voz v7');
    expect(html).toContain('DeepFilterNet3 original');
    expect(html).toMatch(/checked="" value="isolation-v7"/);
    expect(html).not.toMatch(/checked="" value="dfn3"/);
  });

  it('shows the model the service reports', () => {
    const html = renderToStaticMarkup(
      <I18nProvider>
        <NoiseModelCard reportedModel="dfn3" />
      </I18nProvider>,
    );
    expect(html).toMatch(/checked="" value="dfn3"/);
    expect(html).not.toMatch(/checked="" value="isolation-v7"/);
  });

  it('offers DeepFilterNet3 only when the service reports it installed', () => {
    expect(noiseModelOffered('dfn3', ['isolation-v7', 'dfn3'])).toBe(true);
    expect(noiseModelOffered('dfn3', ['isolation-v7'])).toBe(false);
    expect(noiseModelOffered('dfn3', undefined)).toBe(true);
    const html = renderToStaticMarkup(
      <I18nProvider>
        <NoiseModelCard availableModels={['isolation-v7']} />
      </I18nProvider>,
    );
    expect(html).toContain('noise-model-option-isolation-v7');
    expect(html).not.toContain('noise-model-option-dfn3');
    // The running model stays visible even if its files went missing.
    const selected = renderToStaticMarkup(
      <I18nProvider>
        <NoiseModelCard reportedModel="dfn3" availableModels={['isolation-v7']} />
      </I18nProvider>,
    );
    expect(selected).toContain('noise-model-option-dfn3');
  });

  it('turns the voice isolation toggle off only for DeepFilterNet3', () => {
    expect(isolationToggleAvailable('dfn3')).toBe(false);
    expect(isolationToggleAvailable('isolation-v7')).toBe(true);
    // An older service that does not report the model keeps the toggle.
    expect(isolationToggleAvailable(undefined)).toBe(true);
    expect(ptBR.voiceProfile.dfn3EqOnlyNotice).toContain('equalizador');
  });

  it('validates model names', () => {
    expect(isNoiseModel('dfn3')).toBe(true);
    expect(isNoiseModel('isolation-v7')).toBe(true);
    expect(isNoiseModel('rnnoise')).toBe(false);
    expect(isNoiseModel(undefined)).toBe(false);
  });

  it('persists the choice in the browser fallback', async () => {
    expect(await getNoiseModel()).toBe('isolation-v7');
    const result = await setNoiseModel('dfn3');
    expect(result.success).toBe(true);
    expect(await getNoiseModel()).toBe('dfn3');
    const refused = await invokeBridge<{ success: boolean }>('set_noise_model', { model: 'bogus' });
    expect(refused.success).toBe(false);
    expect(await getNoiseModel()).toBe('dfn3');
    await setNoiseModel('isolation-v7');
  });

  it('delegates to the Electron API when present', async () => {
    const fakeWindow: Record<string, unknown> = {};
    (globalThis as unknown as { window: unknown }).window = fakeWindow;
    try {
      const set = vi.fn().mockResolvedValue({ success: true, noise_model: 'dfn3' });
      const get = vi.fn().mockResolvedValue('dfn3');
      fakeWindow.clearcoreApi = { setNoiseModel: set, getNoiseModel: get };
      expect((await setNoiseModel('dfn3')).noise_model).toBe('dfn3');
      expect(set).toHaveBeenCalledWith('dfn3');
      expect(await getNoiseModel()).toBe('dfn3');
      expect(get).toHaveBeenCalled();
    } finally {
      delete (globalThis as unknown as { window?: unknown }).window;
    }
  });
});
