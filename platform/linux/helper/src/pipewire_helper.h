#ifndef PIPEWIRE_HELPER_H
#define PIPEWIRE_HELPER_H

#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdatomic.h>
#include <pthread.h>
#include <string.h>

#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/audio/raw.h>
#include <spa/utils/result.h>

#include "noise_suppressor.h"
#include "clearcore_state.h"
#include "target_resolver.h"
#include "consumer_classifier.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Audio Format Constants */
#define SAMPLE_RATE_HZ          48000
#define AUDIO_CHANNELS          1
#define HOP_SAMPLES             480
#define BYTES_PER_SAMPLE        ((uint32_t)sizeof(float))
#define HOP_BYTES               (HOP_SAMPLES * BYTES_PER_SAMPLE) /* 1920 bytes */
#define DEFAULT_CAPACITY_HOPS   24

/* Node Configuration Constants */
#define NODE_NAME_DEFAULT       "realtime-noise-source"
#define NODE_DESC_DEFAULT       "Realtime Noise Virtual Microphone"
#define MEDIA_CLASS_SOURCE      "Audio/Source"

/* Discontinuity Flags (mirroring crates/contracts/src/audio.rs) */
#define DISCONTINUITY_NONE                    0x00
#define DISCONTINUITY_CAPTURE_DROP            0x01
#define DISCONTINUITY_DEVICE_CHANGE           0x02
#define DISCONTINUITY_GENERATION_CHANGE       0x04
#define DISCONTINUITY_INFERENCE_DEADLINE_MISS 0x08

/* Wire Protocol Version 1 (mirroring crates/contracts/src/wire.rs) */
#define WIRE_VERSION_V1         1
#define WIRE_PAYLOAD_LEN_BYTES  1920
#define WIRE_ENVELOPE_SIZE      1960

/* ClearCore operating modes, the shared state file layout and the studio preset helpers live in
 * clearcore_state.h (no PipeWire dependency, so they can be unit tested without it). */

/**
 * Bounded accumulator for variable capture period sizes.
 */
#define ACCUMULATOR_MAX_SAMPLES 4096
typedef struct sample_accumulator {
    float buffer[ACCUMULATOR_MAX_SAMPLES];
    size_t head;
    size_t len;
} sample_accumulator_t;

/**
 * Binary wire envelope matching Rust WireFrameEnvelopeV1 exactly.
 * Total size: 1960 bytes, 8-byte aligned.
 */
typedef struct __attribute__((aligned(8))) wire_frame_envelope_v1 {
    uint32_t version_le;               /* Version identifier, must be 1 */
    uint32_t payload_len_bytes_le;     /* Length in bytes of samples array (1920) */
    uint32_t flags_le;                 /* Discontinuity bit flags */
    uint32_t reserved_le;              /* Reserved field, must be 0 */
    uint64_t sequence_le;              /* Monotonic frame sequence */
    uint64_t capture_monotonic_ns_le;  /* Capture timestamp in nanoseconds */
    uint64_t generation_le;            /* Audio engine generation counter */
    float samples[HOP_SAMPLES];        /* 480 Float32 LE samples */
} wire_frame_envelope_v1_t;

/**
 * Bounded lock-free single-producer single-consumer ring transport.
 * Operates strictly with bounded preallocated memory and atomic counters.
 */
typedef struct bounded_transport {
    wire_frame_envelope_v1_t *slots;
    size_t capacity;
    _Atomic uint64_t write_idx;
    _Atomic uint64_t read_idx;
    _Atomic uint64_t active_generation;
    _Atomic uint64_t pushed_count;
    _Atomic uint64_t dropped_count;
    _Atomic uint64_t underrun_count;
    _Atomic uint64_t silence_count;
    _Atomic bool active;
} bounded_transport_t;

/* Optional voice-profile C-ABI signatures exported by crates/filter-capi. They are resolved with
 * dlsym at runtime and left NULL when the loaded library predates them (backward compatibility).
 * Every one of them must be called from a control thread, never inside on_capture_process. */
typedef int (*clearcore_set_voice_profile_fn_t)(void *filter, const char *profile_json);
typedef int (*clearcore_clear_voice_profile_fn_t)(void *filter);
typedef int (*clearcore_reload_active_profile_fn_t)(void *filter);
/* Optional (beta.4): the reload split in two so the disk I/O runs outside neural_filter_mutex.
 * prepare reads settings.json + the active profile (never NULL), apply swaps them into the filter
 * in memory (same codes as reload_active_profile), free releases the prepared reload. */
typedef void *(*clearcore_reload_prepare_fn_t)(void);
typedef int (*clearcore_reload_apply_fn_t)(void *filter, const void *reload);
typedef void (*clearcore_reload_free_fn_t)(void *reload);
typedef int (*clearcore_supports_voice_profile_fn_t)(const void *filter);
typedef int (*clearcore_is_voice_profile_active_fn_t)(const void *filter);
/* Optional (libraries with the manifest-driven pDFNet3 Pro v3 filter): diagnostics JSON with the
 * model, runtime (ort:CPU / openvino:NPU|GPU|CPU), fallback reason, profile and latency. Writes a
 * NUL-terminated, possibly truncated string; returns the full length or -1. */
typedef int (*clearcore_status_json_fn_t)(void *filter, char *buf, size_t len);
/* Optional (libraries with the resume reset): zeroes the streaming state of the filter (STFT,
 * recurrent states, v7 FIFOs/gate/level, studio chain), keeping profile and models. Same thread as
 * clearcore_filter_process: the helper calls it from on_capture_process. 0 ok, <0 error. */
typedef int (*clearcore_reset_fn_t)(void *filter);

struct pipewire_helper_context;
struct consumer_node;

/**
 * A link whose output is the virtual microphone, tracked to decide whether someone is recording.
 * Main (control) thread only. Every link global is remembered (out/in node), so links that
 * appeared before the virtual mic node id was known are classified once it is.
 */
typedef struct consumer_link {
    struct pipewire_helper_context *ctx;
    uint32_t id;
    uint32_t out_node;
    uint32_t in_node;
    bool tracked;                  /* out_node is the virtual mic: bound and classified */
    consumer_class_t link_class;   /* from the link info props (link.passive) */
    struct consumer_node *node;    /* input node (shared by its links) */
    struct pw_proxy *proxy;
    struct spa_hook proxy_listener;
    int sync_seq;                  /* core sync sent after binding: fail-open on timeout */
    bool sync_pending;
    bool counted;                  /* counted in active_consumer_links */
    bool reported_passive;
} consumer_link_t;

/** Input node of one or more tracked links, bound for its info props (stream.monitor, ...). */
typedef struct consumer_node {
    struct pipewire_helper_context *ctx;
    uint32_t id;
    consumer_class_t node_class;
    struct pw_proxy *proxy;
    struct spa_hook proxy_listener;
    unsigned refs;
} consumer_node_t;

/**
 * PipeWire Native Helper Context.
 */
typedef struct pipewire_helper_context {
    struct pw_main_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_stream *stream;                  /* Output/source stream (realtime-noise-source) */
    struct spa_hook stream_listener;
    struct pw_stream *capture_stream;          /* Input/capture stream (from physical microphone) */
    struct spa_hook capture_listener;
    struct spa_hook core_listener;
    struct pw_registry *registry;
    struct spa_hook core_events_listener;
    int sync_seq;
    bool sync_done;
    bounded_transport_t transport;
    sample_accumulator_t accumulator;
    noise_suppressor_t suppressor;
    void *neural_lib_handle;
    void *neural_filter;
    int (*neural_process_fn)(void *filter, const float *in_samples, float *out_samples);
    void (*neural_free_fn)(void *filter);
    int (*neural_set_preset_fn)(void *filter, uint8_t preset); /* optional: NULL on an old library */
    int applied_preset;                                        /* CLEARCORE_PRESET_* last applied */

    /* Voice profile control (optional: NULL when the loaded library predates them, so older
     * libclearcore_filter.so builds keep working without relinking the helper). */
    clearcore_set_voice_profile_fn_t neural_set_voice_profile_fn;
    clearcore_clear_voice_profile_fn_t neural_clear_voice_profile_fn;
    clearcore_reload_active_profile_fn_t neural_reload_active_profile_fn;
    clearcore_reload_prepare_fn_t neural_reload_prepare_fn; /* optional: NULL on an old library */
    clearcore_reload_apply_fn_t neural_reload_apply_fn;     /* optional: NULL on an old library */
    clearcore_reload_free_fn_t neural_reload_free_fn;       /* optional: NULL on an old library */
    clearcore_supports_voice_profile_fn_t neural_supports_voice_profile_fn;
    clearcore_is_voice_profile_active_fn_t neural_is_voice_profile_active_fn;
    clearcore_status_json_fn_t neural_status_json_fn; /* optional: NULL on an old library */
    clearcore_reset_fn_t neural_reset_fn;             /* optional: NULL on an old library */

    /* Serializes the filter between the realtime thread (process/reset/preset, trylock only:
     * a busy filter makes that hop fall back to the DSP suppressor, never blocks) and the main
     * thread (profile reload, which may also switch the noise model, status, free: blocking). */
    pthread_mutex_t neural_filter_mutex;
    /* A resume reset that found the filter busy runs before the next hop that gets the lock
     * (realtime thread only). */
    bool neural_reset_deferred;

    /* Resume reset: set by the main thread right before pw_stream_set_active(capture, true),
     * consumed (atomic exchange) at the start of the next on_capture_process, which then clears
     * the accumulator, the DSP suppressor and the filter and bumps the transport generation. No
     * lock on the realtime thread; the filter is never touched concurrently with a hop. */
    _Atomic bool reset_pending;
    _Atomic uint64_t stream_resets;
    bool capture_active;                       /* main thread: last pw_stream_set_active(capture) */

    /* Profile reload synchronization.
     * `applied_generation` is the shared-state `generation` value the last reload was driven by;
     * the 250 ms poll timer compares it against `shared_state->generation` to decide if a reload
     * is due. `profile_timer_source` owns the PipeWire loop timer that performs that poll. */
    _Atomic uint32_t applied_generation;
    struct spa_source *profile_timer_source;
    struct spa_source *profile_signal_source;

    clearcore_shared_state_t *shared_state;
    int shared_state_fd;
    uint32_t target_device_id;
    char target_device_name[128];
    known_source_table_t known_sources;        /* Audio/Source node id -> node.name (registry) */
    uint32_t bluetooth_card_id;
    char bluetooth_card_name[128];
    bool bluetooth_is_headset;
    struct spa_source *bt_release_timer;
    uint32_t active_consumer_links;            /* Links counted as recording consumers (not monitors) */
    consumer_link_t **links;                   /* Every link global seen (grows on demand) */
    size_t links_len;
    size_t links_cap;
    consumer_node_t **consumer_nodes;          /* Bound input nodes of tracked links */
    size_t consumer_nodes_len;
    size_t consumer_nodes_cap;
    _Atomic bool running;
    _Atomic bool node_ready;
    _Atomic bool capture_ready;
    uint32_t node_id;
    uint32_t capture_node_id;
    _Atomic uint64_t capture_sequence;
    _Atomic uint64_t process_count;
    _Atomic uint64_t alloc_violations;
    _Atomic uint64_t blocking_violations;
} pipewire_helper_context_t;

/* Format Converter APIs */
void format_converter_zero_silence(float *dest, size_t n_samples);
void format_converter_f32_sanitize(const float *src, float *dest, size_t n_samples);
void format_converter_copy(const float *src, float *dest, size_t n_samples);

/* Transport Bridge APIs */
int transport_bridge_init(bounded_transport_t *transport, size_t capacity);
void transport_bridge_free(bounded_transport_t *transport);
bool transport_bridge_push(bounded_transport_t *transport, const wire_frame_envelope_v1_t *frame);
bool transport_bridge_pop(bounded_transport_t *transport, wire_frame_envelope_v1_t *out_frame);
size_t transport_bridge_available_read(const bounded_transport_t *transport);
size_t transport_bridge_available_write(const bounded_transport_t *transport);
void transport_bridge_set_generation(bounded_transport_t *transport, uint64_t generation);
uint64_t transport_bridge_get_generation(const bounded_transport_t *transport);
void transport_bridge_set_active(bounded_transport_t *transport, bool active);
bool transport_bridge_is_active(const bounded_transport_t *transport);

/* Realtime Processing Callbacks */
void transfer_bounded_buffers(void *userdata);
void on_capture_process(void *userdata);

/* PipeWire Helper Lifecycle */
int pipewire_helper_init(pipewire_helper_context_t *ctx);
int pipewire_helper_start(pipewire_helper_context_t *ctx);
void pipewire_helper_stop(pipewire_helper_context_t *ctx);
void pipewire_helper_destroy(pipewire_helper_context_t *ctx);

#ifdef __cplusplus
}
#endif

#endif /* PIPEWIRE_HELPER_H */
