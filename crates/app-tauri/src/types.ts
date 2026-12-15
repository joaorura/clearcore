export type DenoiseMode = 'Active' | 'Bypass' | 'Mute';

/**
 * Neural model of the virtual microphone: `isolation-v7` (voice isolation, pDFNet3 Pro v7, uses
 * the voice profile) or `dfn3` (the original DeepFilterNet3, noise reduction only; the voice
 * profile is optional and only sets the EQ).
 */
export type NoiseModel = 'isolation-v7' | 'dfn3';

export const NOISE_MODELS: readonly NoiseModel[] = ['isolation-v7', 'dfn3'];

export function isNoiseModel(value: unknown): value is NoiseModel {
  return typeof value === 'string' && (NOISE_MODELS as readonly string[]).includes(value);
}

export interface SetNoiseModelResult {
  success: boolean;
  noise_model?: NoiseModel;
  error?: string | null;
}

export interface EngineStatus {
  state: string;
  is_terminal: boolean;
  can_restart: boolean;
  mode: DenoiseMode;
  crash_count_15m: number;
  total_crashes: number;
  filter_intensity?: number;
  voice_leveler?: number;
  voice_leveler_intensity?: number;
  voice_isolation_intensity?: number;
  /** Selected neural model (service-reported, beta.4+). */
  noise_model?: NoiseModel;
  /** Models this installation can run (`dfn3` only when models/stateful is installed). */
  noise_models_available?: string[];
  /** False with `dfn3`: the voice isolation is not available in that model. */
  voice_isolation_available?: boolean;
  /** A stored voice profile is used for its EQ only (`dfn3`). */
  voice_profile_eq_only?: boolean;
  /** Enrollment jobs running in the daemon right now; absent or empty when none. */
  active_enrollment_jobs?: ActiveEnrollmentJobWire[];
}

export interface ActiveEnrollmentJobWire {
  job_id: string;
  kind: 'sample' | 'profile';
  stage: string;
}

export interface VirtualMicStatus {
  platform?: 'linux' | 'windows' | 'macos' | string;
  platform_label?: string;
  present: boolean;
  node_id: number | string | null;
  node_name: string;
  node_description: string;
  driver_status?: string;
  driver_bundle?: string;
  driver_installed?: boolean;
  install_inf?: string;
  is_default: boolean;
  format?: string;
  rate?: number;
  channels?: number;
  quantum?: number;
  error?: string;
}

export interface InputDeviceInfo {
  id: string;
  name: string;
  is_default?: boolean;
  nodeName?: string;
  idle?: boolean;
}

export type StudioPreset = 'Natural' | 'Podcast' | 'Broadcast' | 'Off';

export interface VoiceSample {
  id: string;
  title: string;
  category?: string;
  timestamp: string;
  durationSec: number;
  audioUrl?: string;
  isInitialStep?: boolean;
}

/** A call take as listed by the service (fields it does not send stay absent, never invented). */
export interface CallSuggestionTake {
  id: string;
  title?: string;
  timestamp: string;
  durationSec?: number;
  snrDb?: number;
  audioUrl?: string;
  speech_seconds?: number;
  device_label?: string;
}

export interface VoiceProfileStatus {
  is_enrolled: boolean;
  active_samples_count: number;
  /** Service-reported only; never invented by the renderer. */
  embedding_dim?: number;
  /** Service-reported only; never invented by the renderer. */
  neural_eq_calibrated?: boolean;
  gain_boost_db?: number;
  is_voice_profile_active?: boolean;
  stored_voice_profile_id?: string | null;
  voice_profile_error?: string | null;
  voice_profile_selected?: boolean;
  active_voice_profile_id?: string | null;
  /** Service-reported (GetStatus): the service holds a stored profile. */
  has_voice_profile?: boolean;
  /**
   * Service-reported (GetStatus): the active isolation model can apply a voice profile.
   * `undefined` (older service) means unknown and keeps the build available.
   */
  voice_profile_supported?: boolean;
  /**
   * Service-reported (GetStatus), development only: 'pdfnet3-dev' while the unsigned pDFNet3
   * (M2 NO-GO checkpoint) is the isolation model, 'base' otherwise. `undefined` = older service.
   */
  dev_base_model?: 'pdfnet3-dev' | 'base';
  /** Service-reported fixed code (`DEV_MODEL_*`) when the configured development model is not in use. */
  dev_base_model_error?: string | null;
  /**
   * Service-reported (GetStatus): isolation model of the live backend. 'pdfnet3-pro' is the
   * bundled model (the only production one); 'none' means it is unavailable. `undefined` = older service.
   */
  isolation_model?: 'pdfnet3-pro' | 'pdfnet3-dev' | 'base' | 'none';
  /** Service-reported fixed code (`MODEL_*`) while the isolation model is unavailable. */
  isolation_model_error?: string | null;
  /**
   * Service-reported (GetStatus, profile schema v2): `none`, `active`, `stored` (valid but not
   * applied) or `outdated` (a v1 FiLM profile: regenerate it from the saved samples).
   */
  voice_profile_state?: 'none' | 'active' | 'stored' | 'outdated';
  /** Service-reported: the stored profile is a v1 (gamma/beta) one and cannot be applied. */
  voice_profile_outdated?: boolean;
  /** Service-reported: an outdated profile can be regenerated from the stored samples. */
  voice_profile_can_regenerate?: boolean;
  /** Service-reported: id (`pdfnet3-pro-v3-full`) and label (`pDFNet3 Pro v3`) of the profile model. */
  voice_profile_model_id?: string;
  voice_profile_model_label?: string;
  /** Service-reported: whether voice isolation is enabled in settings. */
  voice_isolation_enabled?: boolean;
  /** Service-reported (GetStatus): voice isolation intensity level (0-100). */
  voice_isolation_intensity?: number;
}

