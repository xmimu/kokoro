# Changelog

All notable changes to Kokoro are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
this project adheres to [Semantic Versioning](https://semver.org/).

---

## [0.7.0] — 2027-01-02

### Added

- [Control-side propagation](docs/SPATIAL_AUDIO.md#多层遮挡和滑动门) in Rust and C
  combines layered ray hits with diffraction through openings and transmission
  through sliding panels. Hosts supply collision results and scene geometry.

- [Music containers](docs/MUSIC.md) share an instance clock across layers,
  parameter blends, crossfading segments and one-shot stingers. Beat and bar
  starts use fractional tempo spans. Sync groups reserve capacity together,
  retry or fail together and report parent IDs and effective deadlines.

- Added per-engine structured logs, category filters, repeat summaries and
  loss counters. C hosts can read batches or pump an optional callback.
- Game events, JSONL recordings and profiler subscriptions have independent
  queues. Stream and route detail has its own render ring. Records carry a
  session ID and sequence number. Failed writes preserve the recording.
- Rebuild C hosts with the new `KokoroEngineConfig`, `KokoroVoiceEvent`
  and `KokoroDiagnostics` layouts. See [diagnostics](docs/DIAGNOSTICS_PLAN.md).

### Changed

- Unified continuous inputs as parameters and clip conditions as selectors.
  Inherited selectors resolve at submission. Global-only conditions ignore
  both object and one-shot overrides. Mix layers and snapshots share a layer ID.
- Rebuild C hosts with the matching header. Engine configuration, event
  descriptors and object submission signatures changed. Both immediate and
  scheduled instances accept optional per-call inputs. See the
  [API guide](docs/API.md) and [naming table](docs/NAMING_PLAN.md).
- Updated the offline checker and its JSON fixtures to use the same selector
  conditions and lookup order as the runtime.

## [0.6.1] — 2027-01-01

### Fixed

- Silence non-finite PCM before resampling, isolate byte keys from file aliases,
  and check asset identity on event registration and replacement.
- Bound render work during stream starvation. Refresh scene state and weighted
  snapshot gains before voice admission, reset late policies on slot reuse,
  and reclaim retired effects when the renderer is dropped.
- Keep overlapping peaks in the lookahead limiter window. Use double precision
  for biquad feedback and evaluate smoothed gains without cumulative drift.
- Share synthetic fixtures through the development-only `kokoro-testdata`
  crate and run the tests from unpacked archives in CI.

## [0.6.0] — 2027-01-01

This release combines the 0.5 mixing milestone with 0.6 spatial audio.
There is no separate 0.5 release.

### Upgrade notes

- Rebuild C hosts with the matching [header](crates/kokoro-ffi/include/kokoro.h).
  The layout of `KokoroEventDesc` changed with the addition of `spatial_profile`.
- See the [validation plan](docs/history/PLAN_05_06.md) for remaining device
  and listening checks.

### Changes

- Reduced moving-source convolution cost with 16-frame FIR groups and
  single-pass fractional delay accumulation. Added [four-listener timing](docs/hrtf/HRTF_PRIORITY.md)
  and [silent device tests](docs/hrtf/HRTF_DEVICE.md) with complete phase traces.
- Corrected late polar arrivals in sparse HRTF grids and improved the optional
  KEMAR spectral calibration while preserving measured responses. See the
  [held-out measurements and remaining errors](docs/hrtf/HRTF_HIGH_BAND.md).
- Added an optional [16x true-peak limiter](docs/mixing/TRUE_PEAK.md) for Rust, C
  and Godot with linked channels and compensated bypass. Improved near-unity
  alias rejection and reduced the cost of high-rate PCM resampling.

- Global bus RTPCs support volume, filter frequency, Q and send gain. Atomic
  binding batches support six curves, priority overrides, additive and
  multiplicative layers, and custom smoothing. Long fades retain fractional
  precision. Per-effect bypass and atomic send graph replacement are available.
  Opt-in per-group processing latency compensation and Linear/Balanced/High
  runtime resampling. See [mix automation](docs/mixing/MIX_AUTOMATION.md).
- Rust spatial audio: up to four listener views, Doppler on real and virtual
  timelines, timestamped host occlusion and per-voice reverb zone sends.
  Exhaustive matches on `AttenuationModel` must handle the new `Curve` variant.
  Optional filtered occlusion and stereo binaural rendering with a built-in
  parametric model or host-supplied HRIRs. See [spatial audio](docs/SPATIAL_AUDIO.md).
- Events and individual voices support Auto, Pan, Parametric and three HRTF
  update rates. Spatial playback retains its input history when panned so
  delayed impulses can fade back in smoothly. Per-voice changes after source
  completion preserve pending FIR tails.
- **C ABI change.** Rebuild hosts with the current header. `KokoroEventDesc`
  now includes `spatial_profile`. Rust, C and Godot expose voice overrides
  and batch bus automation.
- [Offline SOFA compilation](docs/HRTF.md) for a subset of SimpleFreeFieldHRIR,
  with rate conversion, ear delays and opt-in tail loss limits. Load compiled
  banks with `kokoro_hrtf::CompiledHrtf` or `kokoro_engine_set_hrtf_bank`.
- Opt-in time-aligned bilinear interpolation for measured elevation rings in
  Rust and C, with nearest-neighbor reference and held-out direction checks.
- Sparse elevation interpolation now accounts for opposing octave slopes and
  the change in head shadow near a pole. Irregular banks can opt into spherical
  interpolation. The built-in HRTF feature now ships [Viking T](docs/hrtf/HRTF_VIKING.md)
  with 1,513 measured directions and 166/128 taps at 44.1/48 kHz. Include the
  [CC BY 4.0 credits](crates/kokoro-hrtf/THIRD_PARTY_NOTICES.txt) with distributions.
  A mirrored input history reduces FIR processing time for moving sources.
- Rust and C support [fixed or adaptive binaural voice limits](docs/hrtf/HRTF_RUNTIME.md)
  with priority selection, transitions to stereo panning and load statistics.
  Scheduled voices and streams waiting to bind no longer take audible slots.
- `EngineControl::diagnose_bank_update` collects field-level errors and warns
  about tighter concurrency caps. `audio_check --batch` checks a JSON manifest,
  including selection probes, asset payloads and simultaneous stream demand.
- `VoiceTrace::write_json_line`, `audio_check --trace-jsonl` and `footstep_trace`
  export playback records on the host. `set_playback_diagnostics` enables stream
  and route transitions in the existing Rust/C queue. The notification layout is unchanged.
  Rust exhaustive matches on `VoiceEventKind` need to
  handle `StreamWaiting`, `StreamStarved`, `StreamReady`, `StreamWaitCancelled`,
  `RouteMuted` and `RouteRestored` even when the extra notifications are off.

## [0.4.0] — 2026-12-29

### Upgrade notes

- **Breaking C ABI change:** `kokoro_engine_poll_voice_event` writes an enlarged
  `KokoroVoiceEvent`. Recompile callers with the [matching header](crates/kokoro-ffi/include/kokoro.h)
  and update foreign-language bindings before loading the new library. A 0.3
  event buffer is too small. The single polling entry point now reports the
  instance, object, asset revision, event, bus, requested frame, actual frame
  and transition cause alongside `handle`, `kind` and `reason`.
- **Rust:** update struct literals for `EventDefinition`, `VoiceEvent` and
  `EngineStats`. Handle `Virtualized` and `Realized` events and the new
  `LogicalCapacity`, `BelowThreshold` and `RadiusBudget` rejection reasons in
  exhaustive matches. `create_engine` keeps the existing admission mode;
  use `create_engine_with_voice_management` to opt in to virtualization.
- **Godot:** the GDExtension, demo and build scripts moved to
  [kokoro-godot](https://github.com/xmimu/kokoro-godot). The adapter uses the
  Rust facade and has an independent release cycle.

### Added

- Add separate logical and real voice limits, group budgets and reservations,
  audibility thresholds with hysteresis, priority and gain ordering, and
  explicit virtualization and recovery in Rust and C. Add versioned C
  configuration, event policies and voice management statistics.
- Add the `ContinueToPlay`, `Kill`, `Virtualize` and `KillIfFiniteElseVirtual`
  policies, the `Restart`, `Resume` and `PlayFromElapsedTime` clocks, source-aware
  `Auto` selection and finite virtual timeouts. Support asynchronous stream
  handoff, stopping virtual voices, and effect memory budgets and reset rules.
- Add Max Within Radius with preallocated spatial buckets. Each group shares
  its `max_radius_checks` allowance across an internal block. Group decisions
  are independent; paused owners count, and replacement tries the weakest
  eligible neighbor first. `RadiusBudget` identifies exhausted work budgets.
- Add `validate_bank_update` and the [audio_check](crates/kokoro/examples/audio_check.rs)
  offline example. Add Rust `poll_voice_trace` and C
  `kokoro_engine_schedule_instance` to correlate scheduled starts and results.

### Changed

- Give each mix layer an independent gain ramp and release. The 64-layer
  limit per engine includes queued layers and pending releases. Apply a low-pass
  filter before downsampling and accelerated playback when the filter window
  is available. `resample_linear` remains available for unfiltered conversion.
- Use packet seeks for supported single-track WAV, FLAC and OGG/Vorbis streams,
  with sequential fallback. Charge the shared budget for actual decoded output
  frames and prioritize the least buffered ready streams.
- Index emitter positions and voice handles for plan updates, cache mixer
  route gains, and reuse unchanged scores for starts on the same sample.
  Limit render-side plan exchange to one attempt per block.
- Smooth reverb and compressor controls and increases to the limiter ceiling.
  Lower ceilings apply immediately. Clamp Gain to 0–4 and limiter release to
  1–2000 ms. Include boxed effects and buffer capacities in memory accounting
  and saturate effect-chain latency sums.

### Fixed

- Reject additional plays while the surviving instances of a reloaded event
  exceed its new cap. Validate loop bounds and contradictory clip requirements
  before publishing a bank. Preserve the previous registry on failure.
- Keep finite virtual timeouts and elapsed-time EOF running during stream
  handoffs. Align prefilled readers to the live cursor and restore the five-second
  total timeout for synchronous prefill. Ready PCM can play during handoff.
- Reject below-threshold `Kill` requests before stealing a slot or triggering
  cooldown. Correct group admission and reserved-slot handling, recheck
  audibility on explicit recovery and restore lowest-priority victim selection
  in the default engine. Count short-lived virtual voices in peak statistics.
- Release rejected Bus and Voice effects outside control locks, clear shutdown
  charges, respect effect reset declarations and keep the live command count
  within queue capacity.
- Batch finite PCM and streaming voices using pitch and available input, keep
  elapsed-time pitch ramps across recovery, and cancel obsolete handoffs before
  the old reader is detached. Predict threshold crossings through RTPC, Bus,
  player, mix-layer and Send ramps. Exclude tails and underrun silence from
  source counts.
- Resolve mixed-loop `Auto` per selected clip. Managed finite `Restart`/`Resume`
  now require a positive timeout even for host-only virtualization. Normalize
  loop seeks before reopening and run offline logic once per internal block.
- Validate C slice lengths and event and RTPC enum values. Distinguish null
  required strings from malformed UTF-8. Report unsupported default output
  channel counts with `UnsupportedChannelCount`.

### Verification

- Add `stress-test --mode virtual` and `--mode managed`, including allocation
  tracking, synchronized starts, movement, recovery and RTPC workloads. Enforce
  callback deadline and RSS limits in both streaming modes. Add strict rustdoc
  and workspace packaging to CI, and version local library dependencies.
- The [Windows soak and Godot tests](docs/TESTING.md) include ten minutes of
  CPAL playback and Godot 4.8 Dummy and WASAPI smoke tests. Three ten-minute
  paced workloads had zero underruns and three deadline misses across 337,500
  renders. See [benchmarks](docs/BENCHMARKS.md) for recovery latency at both
  bandwidth limits and the one-hour offline DSP run.

---

## [0.3.0] — 2026-12-25

### Audio Logic and instance observability

- Add `EngineControl::tick_logic()`, publishing a versioned priority plan for
  active instances. The renderer reads the latest complete plan once per block
  from a preallocated triple buffer without locks, validates object/route
  versions and live instances, retries future-effective entries and never
  revives stopped instances from stale plans.
- Add a bounded control-side instance registry and `instance_state` /
  `instance_reject_reason` queries. Terminal records are evicted FIFO at
  capacity; rejection reasons are written before the terminal state becomes
  visible.
- Add C `kokoro_engine_instance_status` with `KOKORO_INSTANCE_*` status codes and
  Godot `instance_status(instance)`, both queryable without polling
  notifications.

- Add `EngineStats::pending_commands`, exposing the control-side command queue
  depth without changing the C `KokoroStats` layout.
- Add `kokoro-backend::render_offline_with_logic` and drive `tick_logic` per
  block in the `offline-render` example. Add `stress-test --mode logic` for
  dense object updates and concentrated scheduling benchmarks.

### Build compatibility

- Fix the Rust 1.101 Clippy failure in stream session accounting while keeping
  Rust 1.94 support and the existing session limit.
- Remove unused dependencies and inherit the workspace keywords and categories
  in the `kokoro` crate.

---

## [0.2.1] — 2026-12-25

### Middleware runtime

- Add Audio Objects, single-voice Event Instances, per-post and object Switches,
  scoped RTPC overrides, importance bias and atomic Rust instance status.
- Admit scheduled replacements at their sample boundary. Add late policies,
  `Scheduled` / `Cancelled` results and lifecycle headroom in the command FIFO.
- Share up to two stream workers per engine, bound sessions and prefill scoped
  plays asynchronously. Legacy plays and Seek retain synchronous prefill.
- Separate player volume and weighted mix layers from snapshots. Support acyclic
  Send routing independent of creation order, advance muted DSP, expose bus
  meters, smooth Delay and Biquad changes and separate attenuation from panning.
- Stage asset revisions and event replacements together. Godot reloads reread
  the source bytes. Extend C and Godot APIs without changing legacy C layouts.
- **Migration:** call `maintain()` periodically; `stats()` now only reads counters.
  `active_voices` includes pending plays; `total_plays` counts admissions. Rust
  callers matching voice notifications exhaustively must handle the new variants.

### Stability follow-up

- Move commands, garbage and notifications to separate wait-free `rtrb` SPSC
  rings; serialize only the control endpoints. Consolidate voice retirement and
  effect parameter validation; keep Switch/State tables on the control side.
- Open and prefill streams outside the registry lock, revalidate the selected
  definition and commit selection state only after submission. Park paused
  producers, advance stop fades through underruns and retire fast streams at EOF.
- Wrap streaming clip loop regions at the clip's loop bounds (including Seek and
  region-bounded EOF), retry stream worker startup and wake prefetch on resume.
- Reject empty audio before stealing. Cancel scheduled starts at the exact block
  boundary, detach unpositioned emitters and preserve event identity, concurrency
  and cooldown history across reloads.
- Preserve Biquad tails and consistent cutoff limits through snapshot restore.
  Extend draining when appending an effect. Match synchronous and incremental
  resampling lengths; reserve load capacity and payload bytes before input copies.
- Initialize C output storage before borrowing it. Add distinct error codes,
  per-thread handle status, stop-with-fade, asset unloading, event replacement
  and configurable effect limits without changing the existing config layout.
- Accelerate contiguous, unmodulated PCM playback. Read Windows working set in
  process. Verify all 36 matrix cells and Godot 4.8 reload on Dummy and WASAPI.

### Fixed

- Concurrent C control/render calls no longer create overlapping mutable engine
  references; simultaneous renders return `KOKORO_ERR_BUSY`.
- Bounded render command batches, allocation-free bus activation and bounded
  garbage backpressure including all voice effects.
- Validate new playback before stealing; reclaim emitter and stateful event
  registration capacity; cancel scheduled voices before they start.
- Shared decoded/streaming sampler, fractional loop wrapping, correct EOF and
  sample-counted tails, initial spatial attenuation and block-independent ramps.
- Atomic snapshots, explicit capacity/parameter errors and independently
  addressable effect instances with constructor-default snapshot capture.
- Serialize Seek ownership publication with maintenance; preserve old producers
  until replacement, expose stream failures and underrun counts.
- Mode-aware cache validation, collision-safe unloading and source-rate metadata
  preservation during async resampling.
- Godot bus failures no longer target Master; event reload replaces definitions
  and emitter nodes release their IDs.

### Added

- Playback execution notifications with rejection reasons, emitter/send removal,
  renderer-closed errors and bounded cancellable async loading (two workers).
- Live-asset and pending-load payload accounting; documented budget scope.
- PCM, concurrency and allocator regressions; cross-platform CI and a real C
  header compile/link/run smoke test. Stress PASS includes deadline/RSS checks.
- `standalone-player --soak-seconds <seconds>` realtime streaming soak mode with
  loop-region wrapping, underrun/drop/backend-error and device-clock checks.

### Compatibility

- Unknown effect/parameter names and conflicting cache load modes now return
  errors. Name-based effect updates affect the first matching instance.
- `max_event_states` limits registered stateful events; clip selection occurs at
  submission for both source modes. Construct definitions with `EventDefinition::new`.
- Snapshot effect parameters now carry an insertion `index`.

## [0.2.0] — 2026-12-25

### Added

- `examples/stress-test`: custom stress/benchmark tool (no extra dependencies)
  - `--mode matrix`: 36 cells (100/256/512 voices x 64/128/256/512 block sizes
    x 44.1/48/192 kHz), Markdown table output.
  - `--mode churn`: high-frequency Play/Stop with invariant and RSS checks.
  - `--mode long`: long-run memory stability with periodic voice replacement.
  - `--mode steady`: single configuration with `--spatial` / `--effects` options.
- `docs/BENCHMARKS.md`: environment, full matrix table, churn and 10-minute
  long-run results, interpretation and limitations.
- 4 unit tests for the stress tool (timing percentiles/mean, CLI parsing).
- 0.2 stage 1: runtime effect parameters and new DSP effects:
  - `AudioCommand::SetBusEffectParam` with fixed-size inline names;
    `EngineControl::set_bus_effect_param` / `set_master_effect_param` with
    validation (unknown bus, non-finite value, empty/too-long names).
  - New effects: `Compressor` (stereo-linked feed-forward, soft knee, smoothed
    makeup), `Reverb` (Freeverb-style 8 combs + 4 allpasses per channel),
    `Chorus` (stereo modulated delay, smoothed parameters, feedback).
  - Godot `KokoroAudioManager`: `add_compressor_effect`,
    `add_reverb_effect`, `add_chorus_effect`, `set_bus_effect_param`; demo
    uses the new effects and runtime parameter update.
  - 13 new tests (10 DSP + 3 engine integration/validation).
- 0.2 stage 2: RTPC / State / Switch parameter systems:
  - `AudioCommand::SetRtpc` / `SetSwitch` / `SetState` and
    `EngineControl::set_rtpc` / `set_switch` / `set_state`; preallocated
    renderer slot tables (`EngineConfig.max_rtpcs/max_switches/max_states`,
    default 64), fixed-size inline names, zero allocation on the audio thread.
  - `RtpcBinding` / `RtpcTarget::{Gain, Pitch, Pan}`: continuous RTPC values
    mapped linearly to voice gain/pitch/pan with 5 ms smoothing, applied to
    existing voices in real time and used to initialize new voices.
  - `ClipDefinition::with_switch` / `with_state` and `SwitchRequirement` /
    `StateRequirement`: clips are filtered by active global switch/state at play
    time (Single/Random/WeightedRandom); unmatched plays are rejected and counted.
  - Godot `KokoroAudioManager`: `set_rtpc`, `set_switch`, `set_state`;
    `AudioEvent` exported clip condition arrays and RTPC parallel arrays; demo
    drives music gain with `MusicEnergy` RTPC.
  - 4 new engine tests (RTPC gain/pan, RTPC pitch rate, switch/state selection,
    validation).
- 0.2 stage 3: Send/Return buses and Snapshots:
  - Preallocated per-bus send slots (`MixerConfig.max_sends_per_bus`,
    `EngineConfig.max_sends_per_bus`, default 4); post-fader sends with 5 ms
    gain smoothing; target bus must be created before source (return buses
    created first); master cannot be a source; solo propagates through sends.
  - `EngineControl::set_bus_send` / `AudioCommand::SetBusSend`; Godot
    `KokoroAudioManager::set_bus_send`.
  - Control-side bus state tracking and named snapshots
    (`save_snapshot` / `apply_snapshot` / `remove_snapshot` / `snapshot`),
    covering bus volume/mute/solo and send gains; applying a snapshot uses the
    regular commands (5 ms smoothing) and mutes sends absent from the snapshot.
    Godot exposes `save_snapshot` / `apply_snapshot` / `remove_snapshot`.
  - Demo creates a `Reverb` return bus and sends `SFX` into it; smoke test
    covers snapshot save/apply/remove.
  - 3 new tests (1 mixer send routing + solo propagation, 2 engine send and
    snapshot integration).
- 0.2 stage 4: Streaming / background decoding MVP:
  - `kokoro-decoder`: `StreamDecoder` incremental decode + stateful linear
    resampling, `StreamSource::{File, Bytes}`, `StreamChunk`, metadata helpers.
  - `kokoro-assets`: `AssetSource::{Decoded, Streaming}`, `StreamingSource`;
    `load_file_streaming` / `load_bytes_streaming`; accessors
    `decoded_buffer` / `streaming_source` / `is_streaming`.
  - `kokoro-engine`: `load_asset_file_streaming` / `load_asset_bytes_streaming`;
    per-stream background decoder thread with `rtrb` lock-free ring buffer,
    ~0.25 s capacity, 2048-frame prefill, automatic looping in the producer;
    control-side streaming clip preselection (mirrored switch/state + RNG);
    stream handles returned through the garbage queue; voice streaming
    interpolation/rate/RTPC/fade/spatial with underrun silence handling.
  - `kokoro-godot`: `AudioEvent.streaming`; manager loads clips through the
    streaming asset path; demo music uses streaming.
  - 8 new tests (3 decoder stream, 1 assets streaming, 4 engine streaming);
    total workspace tests: 76 passed.
  - C ABI still covers only 0.1 functionality. Streaming MVP does not yet
    include seek, async load callbacks/futures or memory-budget policies
    (completed in stage 5 below).
- 0.2 stage 5: event/scheduler/voice-effect/async/C ABI completion:
  - Streaming: `EngineControl::seek_voice` restarts a streaming voice at a
    target frame using a prefilled replacement StreamSession, `SeekStream`
    command, old stream returned through garbage; control-side voice-stream
    mapping; `LoadMode::{DecompressOnLoad, Streaming}` and
    `load_*_with_mode`; async loading via `AssetLoadHandle` +
    `load_asset_file_async` / `load_asset_bytes_async` / `poll_asset_load`;
    memory budget via `set_memory_budget` / `memory_usage_bytes` and
    `AssetError::MemoryBudgetExceeded`.
  - Events: `SelectionMode::{Sequential, Shuffle}` (affine permutation with
    random offset per cycle), clip loop regions (`with_loop_region`), event
    cooldown (`with_cooldown_ms`), event state slots and cooldown accounting.
  - Scheduling: `schedule_event*` with sample-accurate in-block start,
    `schedule_event_after*`, `schedule_event_quantized` next-grid helper.
  - Per-voice effects: preallocated `EffectChain` per voice
    (`max_effects_per_voice`), `add_voice_effect`, effect tail frames keep
    voices alive, `EffectChain::pop` returns effects through garbage; Godot
    `add_voice_*_effect` convenience methods.
  - Snapshot tracks and restores effect parameters set via
    `set_bus_effect_param` (`EffectParamState`).
  - C ABI parity: config/event/RTPC descriptors extended; effect add/param,
    RTPC/state/switch, send/snapshot, streaming/seek, async load polling,
    memory budget, scheduling, per-voice effects and header declarations.
  - Stress test `--features` exercises 0.2 DSP/send/RTPC/switch/state/snapshot;
    512 voices @ 48 kHz / block 128 (3 s) passed with RTF 8.68x, load 11.5%,
    RSS +0.0 MB.
  - Godot `AudioEvent` supports cooldown/loop regions/selection modes 3/4;
    manager exposes `schedule_event`, `seek_voice` and per-voice effect
    methods; headless smoke PASS with streaming music.
  - 16 new tests (8 engine, 2 streaming, 4 async load, 1 assets budget,
    1 FFI extended) -> total workspace tests: 92 passed.
  - Remaining limitations: Future/callback async style (polling only),
    layered/multi-track containers, steal fade refinement, band-limited
    resampling, dynamic DSP graph, RTPC-to-filter mapping, interactive music (0.3).
- Verified baselines on Apple M5 Pro (release build): 36/36 matrix PASS,
  worst case 512 voices @ 192 kHz / block 64 = RTF 2.75x (p99 143.1 us vs
  333.3 us budget); 60 s churn = 180,000 voices, RSS +0.1 MB; 10 min audio =
  RSS +0.2 MB.
- Godot demo export validation on Godot 4.7.2 (macOS):
  - WAV imports switched to `importer="keep"` so raw audio files are packed
    into the PCK (required by `FileAccess`-based loading); `include_filter="*.wav"`.
  - Added macOS export preset (`examples/godot-demo/export_presets.cfg`,
    bundle id `com.kokoro.demo`) and enabled
    `rendering/textures/vram_compression/import_etc2_astc=true` in
    `project.godot` (required by Godot 4.7.2 for universal/arm64 macOS export).
  - `--export-release "macOS"` produced a ~166 MB `.app` containing the PCK and
    `Contents/Frameworks/libkokoro_godot.dylib`; exported app passed `--headless`
    and CoreAudio `--smoke-test` (`[SMOKE] RESULT: PASS`).

---

## [0.1.0] — 2026-12-23

First public milestone: **Core Runtime** (FMOD Core–inspired, engine-independent
Rust audio middleware with a Godot 4 adapter).

### Added — Workspace

- Cargo workspace with 11 crates:
  - `kokoro-types`, `kokoro-dsp`, `kokoro-decoder`, `kokoro-assets`,
    `kokoro-spatial`, `kokoro-mixer`, `kokoro-engine`, `kokoro-backend`,
    `kokoro-ffi`, `kokoro-godot`, `kokoro` (facade + prelude)
- Examples:
  - `offline-render` (no audio device required, writes a 5-second WAV)
  - `standalone-player` (CPAL realtime output)
  - `godot-demo` (Godot 4.5 project, GDScript demo, build script)
- Test fixtures: WAV (44.1 kHz mono, 48 kHz stereo), OGG/Vorbis, FLAC.

### Added — Runtime (`kokoro-engine`)

- Split ownership: `EngineControl` (control thread, `Clone + Send + Sync`) and
  `EngineRenderer` (audio thread, exclusive ownership).
- Lock-free bounded command queue via `crossbeam_queue::ArrayQueue`.
- Garbage return queue so the audio thread never frees heap objects.
- Preallocated voice pool with monotonic `VoiceHandle`s.
- Playback: play/stop/pause/resume, loop, volume/pitch, fade-in/out,
  linear interpolation, mono/stereo mapping.
- Event system: `EventDefinition`, `ClipDefinition`, Single/Random/WeightedRandom
  selection, volume/pitch randomization, priority, per-event concurrency
  (`Reject`, `StealOldest`), global priority-based voice stealing.
- Bus lifecycle and routing commands, effect chain commands, listener/emitter
  commands.
- Statistics and audio clock through atomics (`EngineStats`).
- Offline deterministic rendering support.

### Added — Mixer (`kokoro-mixer`)

- Fixed-capacity bus tree with preallocated per-bus scratch buffers.
- Smoothed bus volume (5 ms), mute, solo (with ancestor propagation).
- Effect chain processing in reverse creation order (children before parents).
- Master bus always present (`BusId::MASTER = 0`).

### Added — DSP (`kokoro-dsp`)

- `AudioEffect` trait with block/frame-aware `process(buffer, frames)`.
- `EffectChain` with reserved capacity and prepare/reset/process.
- `SmoothedValue` linear parameter ramping.
- Effects: `Gain`, `Pan`, `Biquad` (low-pass/high-pass RBJ), `Delay`
  (preallocated feedback delay line), `Limiter` (peak limiter).

### Added — Assets & Decoder

- Symphonia-based decoding for WAV, OGG/Vorbis, FLAC and PCM.
- `decode_file` / `decode_bytes` APIs and linear resampling
  (`resample_linear`).
- `AssetManager` with path/key caching, decoded-at-engine-rate buffers,
  register-from-memory and unload.
- Audio assets shared with the audio thread via `Arc<AudioBuffer>`.

### Added — Spatial (`kokoro-spatial`)

- `Listener` with Godot convention (`forward = -Z`, `up = +Y`, `right = +X`).
- Distance attenuation: `None`, `Linear`, `InverseDistance`, `Exponential`.
- Constant-power stereo panning, `behind` detection.
- Doppler pitch math function (implemented and tested, not yet wired to voices).

### Added — Backends (`kokoro-backend`)

- Offline rendering helpers and 16-bit PCM WAV writer.
- CPAL backend: default device discovery, format matching, preallocated scratch,
  sample format conversion (F32/F64/I8/U8/I16/U16/I32/U32), clamp to `[-1, 1]`.

### Added — C ABI (`kokoro-ffi`)

- Panic-safe C API around the engine with `KokoroEngineConfig`,
  `KokoroEventDesc`, `KokoroStats` and `include/kokoro.h`.
- Explicit render driving via `kokoro_engine_render_interleaved`.
- Asset loading from file/bytes, bus/event/voice/spatial/stat functions.

### Added — Godot 4 (`kokoro-godot`)

- GDExtension based on `godot` crate 0.5.6 (`api-4-5`, min Godot 4.5).
- Classes: `KokoroAudioManager` (Autoload `AudioManager`), `AudioEvent`, `AudioBank`,
  `KokoroAudioEmitter3D`, `KokoroAudioListener3D`, `MiddlewareAudioStream`,
  `MiddlewareAudioPlayback`. The node classes use the `KokoroAudio` prefix because
  Godot 4.5+ ships a built-in `AudioListener3D`.
- Single global `AudioStreamPlayback` renders the entire Kokoro mixer via
  `mix_rawptr` (`_mix`).
- Exported `AudioEvent` / `AudioBank` resources, runtime `add_event()`,
  on-demand bus creation, convenience effect registration methods, stats
  dictionary for debug HUDs.
- Demo project under `examples/godot-demo/` with keyboard-driven showcase.

### Added — Documentation

- `README.md` (Chinese) with architecture, quick start, crate map, status.
- `docs/ARCHITECTURE.md`, `docs/ROADMAP.md`, `docs/PROGRESS.md`,
  `docs/API.md`, `docs/TESTING.md`, `docs/GODOT.md`.
- Rustdoc on public items.
- MIT license.

### Verification

- `cargo test --workspace`: 44 passed, 0 failed (48 after adding the stress-test tool in Unreleased).
- `cargo check --workspace --all-targets`: no warnings/errors.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo run -p offline-render`: succeeded, 240,000 frames (5.0 s) at 48 kHz
  stereo, peak 0.950, `sample_position` 240000.
- `cargo build -p kokoro-godot`: produced `libkokoro_godot.dylib` (debug).
- `./examples/godot-demo/build.sh`: release build succeeded (51.5 s, 4.0 MB dylib); release library also passed both Godot smoke tests.
- Godot 4.7.2 (macOS): `--import` loaded the GDExtension successfully;
  `--headless --path examples/godot-demo -- --smoke-test` and
  `--display-driver headless --audio-driver CoreAudio --path examples/godot-demo -- --smoke-test`
  both printed `[SMOKE] RESULT: PASS`.
- `cargo run -p standalone-player` on CoreAudio (192000 Hz / 2 ch): played 1.2 s,
  2 voices completed, `sample_position=230912`, `master_peak=0.714`.

### Known limitations

- No streaming / background decoding; all assets decoded into memory.
- Linear-interpolation resampling only.
- Event instance ↔ voice is 1:1 (no layered/multi-track containers).
- No RTPC / State / Switch / Snapshot / Send / Return / interactive music.
- No per-voice effects, no runtime effect parameter commands, no dynamic DSP graph.
- Spatial: single listener, no HRTF/occlusion/reverb zones, Doppler not wired.
- Buses cannot be removed; topology is a tree created before use.
- Godot adapter: single global playback, `get_length()` returns 0, `rate_scale`
  ignored, no editor plugin, no bank compiler; call `AudioManager.shutdown()`
  before quitting to avoid a Godot 4.7 ObjectDB leak warning for an active playback.
- Voice stealing cuts immediately (no fade).
- No automatic master limiter.
- C ABI is not frozen.
- Godot and CPAL paths were smoke-tested on Godot 4.7.2 and CoreAudio; stress
  tests and performance baselines are complete (see `docs/BENCHMARKS.md`);
  Godot export validation and human listening checks remain (see
  `docs/PROGRESS.md`).

---
