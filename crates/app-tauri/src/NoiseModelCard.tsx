import React, { useEffect, useRef, useState } from 'react';
import { useI18n } from './i18n';
import { getNoiseModel, setNoiseModel } from './bridge';
import { isNoiseModel, type NoiseModel } from './types';
import { logger } from './utils/logger';

export interface NoiseModelCardProps {
  /** Model reported by the service status poll (wins over the local state when present). */
  reportedModel?: NoiseModel;
  /**
   * Models the service reports as installed (`GetStatus.noise_models_available`). Absent (older
   * service or offline) means "do not restrict"; a model missing from the list is not offered.
   */
  availableModels?: readonly string[];
  /** The service is running (a switch is forwarded right away). */
  serviceRunning?: boolean;
  /** Called after the model changed (the parent refreshes the voice profile view). */
  onChanged?: (model: NoiseModel) => void;
}

/**
 * Choice of the neural model of the virtual microphone (beta.4): voice isolation v7 or the
 * original DeepFilterNet3. Persisted by the service in settings.json; the virtual-mic filter
 * switches between hops without restarting the microphone.
 */
/** A model is offered when the service lists it, or when no list is known. */
export function noiseModelOffered(value: NoiseModel, availableModels?: readonly string[]): boolean {
  return !availableModels || availableModels.includes(value);
}

export const NoiseModelCard: React.FC<NoiseModelCardProps> = ({ reportedModel, availableModels, serviceRunning = true, onChanged }) => {
  const { t } = useI18n();
  const [model, setModel] = useState<NoiseModel>(reportedModel ?? 'isolation-v7');
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: 'ok' | 'error'; text: string } | null>(null);
  const feedbackTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (reportedModel && !busy) setModel(reportedModel);
  }, [reportedModel, busy]);

  useEffect(() => {
    let mounted = true;
    void getNoiseModel()
      .then((value) => {
        if (mounted && !reportedModel && isNoiseModel(value)) setModel(value);
      })
      .catch(() => undefined);
    return () => {
      mounted = false;
      if (feedbackTimer.current) clearTimeout(feedbackTimer.current);
    };
    // Initial read only; later changes come from `reportedModel`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const label = (value: NoiseModel) => (value === 'dfn3' ? t('noiseModel.dfn3Label') : t('noiseModel.isolationLabel'));

  const flash = (kind: 'ok' | 'error', text: string) => {
    setFeedback({ kind, text });
    if (feedbackTimer.current) clearTimeout(feedbackTimer.current);
    feedbackTimer.current = setTimeout(() => setFeedback(null), 4000);
  };

  const choose = async (next: NoiseModel) => {
    if (busy || next === model) return;
    const previous = model;
    setModel(next);
    setBusy(true);
    logger.info('UI', `Switching noise model: ${previous} -> ${next}`);
    try {
      const result = await setNoiseModel(next);
      if (result?.success) {
        flash('ok', t('noiseModel.switchedFeedback', { model: label(next) }));
        onChanged?.(next);
      } else {
        setModel(previous);
        flash('error', result?.error === 'service_unavailable' ? t('noiseModel.serviceOffline') : t('noiseModel.switchFailed'));
      }
    } catch (err) {
      logger.error('UI', `Noise model switch failed: ${err}`);
      setModel(previous);
      flash('error', t('noiseModel.switchFailed'));
    } finally {
      setBusy(false);
    }
  };

  const options = ([
    { value: 'isolation-v7', title: t('noiseModel.isolationLabel'), description: t('noiseModel.isolationDescription') },
    { value: 'dfn3', title: t('noiseModel.dfn3Label'), description: t('noiseModel.dfn3Description') },
  ] as { value: NoiseModel; title: string; description: string }[]).filter(
    // The selected model is always shown, so the user sees what is running.
    (option) => option.value === model || noiseModelOffered(option.value, availableModels),
  );

  return (
    <div className="card" data-testid="noise-model-card">
      <h2 className="card-title">{t('noiseModel.title')}</h2>
      <p style={{ color: 'var(--text-muted)', fontSize: '0.85rem', marginTop: 4, lineHeight: 1.45 }}>
        {t('noiseModel.description')}
      </p>
      <div role="radiogroup" aria-label={t('noiseModel.groupAria')} style={{ display: 'grid', gap: 10, marginTop: 12 }}>
        {options.map((option) => {
          const selected = option.value === model;
          return (
            <label
              key={option.value}
              data-testid={`noise-model-option-${option.value}`}
              style={{
                display: 'flex',
                gap: 10,
                alignItems: 'flex-start',
                padding: '12px 14px',
                borderRadius: 8,
                cursor: busy ? 'progress' : 'pointer',
                background: 'var(--bg-secondary)',
                border: selected ? '1px solid #3b82f6' : '1px solid var(--border-color)',
              }}
            >
              <input
                type="radio"
                name="clearcore-noise-model"
                value={option.value}
                checked={selected}
                disabled={busy}
                onChange={() => void choose(option.value)}
                style={{ marginTop: 3 }}
              />
              <span>
                <span style={{ fontWeight: 600, display: 'block' }}>{option.title}</span>
                <span style={{ color: 'var(--text-muted)', fontSize: '0.82rem', lineHeight: 1.4 }}>{option.description}</span>
              </span>
            </label>
          );
        })}
      </div>
      {busy && (
        <div role="status" style={{ marginTop: 10, fontSize: '0.85rem', color: 'var(--text-muted)' }}>
          {t('noiseModel.switching')}
        </div>
      )}
      {!busy && !serviceRunning && (
        <div role="note" style={{ marginTop: 10, fontSize: '0.8rem', color: 'var(--text-muted)' }}>
          {t('noiseModel.serviceOffline')}
        </div>
      )}
      {feedback && (
        <div className={`feedback-banner ${feedback.kind === 'ok' ? 'success-banner' : 'error-banner'}`} role="status" style={{ marginTop: 10 }}>
          {feedback.text}
        </div>
      )}
    </div>
  );
};
