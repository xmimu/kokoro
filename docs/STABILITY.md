# Runtime stability contracts

## Threads and execution results

`EngineControl` supports multiple control threads; one thread exclusively owns
`EngineRenderer`. C ABI control calls also support concurrency with rendering:
they borrow the opaque engine immutably, and a nonblocking atomic guard grants
exclusive access to its renderer. A second simultaneous render returns
`KOKORO_ERR_BUSY`. Stop and join all callers before destroying an engine.
The output may be uninitialized. The C adapter initializes the writable region
after acquiring the render guard, before borrowing it as `f32` samples. A busy
call leaves the output untouched. `kokoro_last_handle_error()` returns the
calling thread's last play/schedule/async-load status. Queue full, capacity,
closed renderer and budget failures have distinct codes in `kokoro.h`.

A successful playback submission means the command was queued. Poll
`EngineControl::poll_voice_event()` (C: `kokoro_engine_poll_voice_event`, Godot:
`poll_voice_event`) for admission, rejection, completion, stealing and effect
insertion results. Rejections include a reason. The notification queue is bounded;
`dropped_notifications` reports overflow. `stream_underruns` counts affected voice
render segments. Decoder failures during playback produce `StreamFailed`;
preparation failure can reject an instance with `SourceUnavailable`.

Rust `poll_voice_trace()` shares the game cursor with the two simpler polling methods.
C `kokoro_engine_poll_voice_event` returns the full trace: IDs, asset revision,
bus, original requested frame, notification frame and transition cause.
**C ABI change in 0.7.** Rebuild callers with the matching header. Older
`KokoroVoiceEvent`, `KokoroDiagnostics` and configuration layouts are unsafe
to use with this library. Initialize with `kokoro_engine_config_default()`.
`kokoro_engine_schedule_instance` returns an instance ID that can be queried
even when the corresponding notification was lost. Rust exhaustive matches
must account for `RadiusBudget` in
`VoiceRejectReason` and `VoiceTransitionCause`.

`set_playback_diagnostics(true)` (C `kokoro_engine_set_playback_diagnostics`)
enables the six optional event kinds 11–16. The renderer samples the flag once per internal block and
tracks changes in preallocated voice slots. A due stream waiting for prefill or
a restore reports `StreamWaiting`; starvation during mixing reports
`StreamStarved`. `StreamReady`, `StreamWaitCancelled` or termination end a wait.
`RouteMuted` / `RouteRestored` follow the estimated gain through parent and send
paths at admission or render boundaries. Positive gain cannot prove audible PCM.
The switch does not flush queued records. A new observation period may report
an existing mute or wait again.

Basic notifications have `Q + L + 16` slots. Optional transitions have a
separate ring with up to 256 slots. A full ring drops new records and increments
`dropped_notifications` or `dropped_details`. The host merges the two streams
in renderer sequence order. Sequence numbers are local to one session, include
dropped rows and need not follow sample timestamps. Each enabled subscription
has independent overflow counts. Only future events are eligible. A stalled
subscriber cannot delay rendering or reclaiming voices.

The host calls `dispatch_traces` with a bounded budget. Game polls can also
dispatch up to 64 rows when their cursor is empty. Use one reader per
subscription. `write_trace_jsonl` acknowledges a snapshot only after flush.
Retry on a fresh file after any failure. C callbacks run only during explicit
`kokoro_engine_process_logs` calls and receive a borrowed batch. Stop pumping,
unregister the callback, release its context, then destroy the engine.
No diagnostics output runs in the audio callback. Keep servicing `maintain()`
independently of trace export.

Rust `post_event` and `schedule_instance` return a cloneable ticket with an
atomic `state()`. Its terminal state survives notification loss. Dropping the
ticket does not stop playback. Object destruction cancels pending plays and
stops live instances. Emitter removal only detaches spatial tracking.

`EngineControl::instance_state` and `instance_reject_reason` (C:
`kokoro_engine_instance_status`, Godot: `instance_status`) query a bounded
control-side registry without draining notifications. Non-terminal records are
always retained; terminal records are evicted FIFO at capacity
`2*L + Q + min(floor(Q/4), L+1) + 32`. Here `Q = max_commands`, `R = max_voices`,
and `L` is `max_logical_voices` in managed mode and `R` otherwise. Unknown or evicted
instances return `None` / `KOKORO_ERR_INVALID` / an empty dictionary. A full
registry with no terminal record to evict rejects new submissions with
`CapacityExceeded`. Rejection reasons are written before the terminal state
becomes visible.

`EngineControl::tick_logic()` publishes a versioned priority plan outside the
audio callback into a preallocated triple buffer. The renderer reads the latest
published plan once per block through atomics only, after processing commands.
The reader attempts one atomic exchange. If a producer wins the race, the
reader retains its current bank and retries on the next block.
It verifies that the plan is complete, within the entry budget (`2 * L`)
and matches the object/route versions, then updates priorities only for handles
whose instance is still live and non-terminal. Entries whose effective frame has
not been reached yet are retried on later blocks. On a version mismatch or an
incomplete snapshot the renderer keeps its previous plan and retries next block.
A stale plan cannot revive a stopped instance. Plan adoption and priority
updates allocate nothing and never take a lock on the rendering thread.
The renderer builds a sorted handle index in reserved space on plan adoption.
Emitter positions use a sorted dense table. Consecutive starts at one sample
reuse scores until a control command or a rendered span invalidates them.

Emitter IDs are monotonic and never recycled. `destroy_emitter` releases the
slot and detaches existing voices at the emitter's last known position, falling
back to the listener pose at removal if the emitter never had a position. Stale IDs
are rejected. Godot nodes release their IDs on exit; the manager retries releases
after command-queue backpressure. Renderer destruction makes later command
submissions fail with `EngineError::Closed`. Teardown serializes with the
command producer, closes admission and then drains retirements and queued
commands outside the producer lock. This final drain also releases retired
custom effects that own a cloned control handle. Unfinished instance tickets
become `Cancelled` by the time renderer destruction completes, even if control
handles remain alive.

## Realtime work and memory

Commands, garbage and voice notifications use three independent bounded `rtrb`
SPSC rings. Each audio endpoint has exactly one owner. Control callers serialize
their own endpoints with separate mutexes. A suspended control caller cannot
leave a reserved, unpublished slot that the audio thread must wait for.

Each block processes at most the command count observed at its start, capped by
`max_commands + min(max_commands / 4, max_voices + 1)`. Only lifecycle commands
can use the extra slots. They preserve FIFO order and can still fail. Garbage storage
is preallocated with reserves for both a command retiring every voice and every
remaining voice ending in the current block, including per-voice effects.
When this headroom is unavailable, the renderer pauses command consumption while
continuing audio. It never grows the garbage buffer or frees its payloads there.
The host must keep calling `maintain()`; submissions may return `CommandQueueFull`
until maintenance and subsequent render blocks drain the backlog.

`stats()` reads the last completed internal block without reclaiming objects.
The writer publishes alternate atomic buffers and only readers retry. Command
drops and pending commands are read live. The producer reserves the count before
publishing and the sole consumer claims it before releasing the ring slot.
Bus peak and RMS are published together per bus, aggregated
across all its sub-blocks. `CpalStream::error_count()` tracks device errors.

Effect `process`, `set_param`, `reset`, `tail_frames` and `latency_frames` must
obey realtime constraints. Prepare and destroy effects on control threads.
Destroy renderers/backends outside active audio callbacks. Bus and Voice
submissions release control locks before dropping a rejected effect. The
resident-byte estimate includes the boxed built-in effect and its buffers;
shutdown clears outstanding charges for queued and live effects. Source frame
counts exclude tail processing and silence synthesized on underrun.

`render_planar`, `render_interleaved` and `render_block` keep realtime underrun
behavior. `render_planar_offline` and the backend export helpers may wait for
stream prefill, further input or EOF. Keep the control handle alive and call
these offline methods only outside device callbacks. The renderer changes the
decoder pause flag when it consumes Pause, Resume or Seek, so a queued pause
cannot starve an offline block already in progress. After Resume is queued,
the control thread wakes the decoder and lets it refill the ring early. The
voice stays paused until the renderer consumes Resume. A failed enqueue leaves
prefetch unchanged. Seek reports a failure of the old session before replacing it.

`tests/realtime.rs` detects allocation, reallocation and deallocation on the
rendering thread, including bus creation, snapshots, streaming, seek, batched poses,
mix layers, dense scheduled starts, object destruction, effect retirement and a
deliberately stalled garbage consumer. This verifies the covered built-in paths;
custom effects remain responsible for their own realtime behavior.

## Playback and source lifetime

Decoded and streaming assets use `SourceReader` with explicit sample, underrun
and EOF results. Fractional advancement survives underruns. Loop interpolation
wraps to the loop start. EOF enters a zero-input effect-draining phase at the
exact source end frame. Delayed starts do not advance DSP before their start.
Stopping a not-yet-started voice cancels it immediately, including the exact
start boundary. Stop and virtualization fades advance on the output clock
during underruns. While a virtual voice waits for a slot, a live decoder with
too little input to interpolate can stall until the next render segment.
It does not force a per-sample split of the other voices. At EOF
the stream reader counts queued and interpolated samples, including samples skipped
by pitch. Contiguous unit-rate PCM spans with matching channels and steady gain
can use a direct copy; fractional positions, wraps and end blocks use the scalar reader.

Whole-file and chunked downsampling use the same symmetric low-pass filter.
Accelerated voices interpolate between precomputed FIR kernels. They fall back
to linear interpolation when the required history or lookahead is unavailable.
Looping PCM wraps filter taps within the loop after the first pass. Neither
path adds output frames or changes the time at which EOF is reported.

Spatial gain is initialized from the first listener/emitter pose. Subsequent
changes ramp; repeating the same target does not restart a ramp. Delay, Chorus
and Reverb tail estimates account for feedback decay to approximately -100 dB.
Biquad uses a dominant-pole decay estimate. Appending an effect during draining
extends the remaining drain time by that effect's tail.

All clip selection now occurs on the control side under the same registry lock,
for both loading modes. Selector conditions are captured at submission time.
Sequential/Shuffle advance for submitted requests, including requests subsequently
rejected by the renderer. Selection and RNG changes commit only on enqueue.
Opening a stream and waiting for prefill happen outside the registry lock. The
definition, emitter and selection are checked again before publication. When the
selection keeps changing, the caller gets a stream error after three opens.
Synchronous opens wait up to five seconds for prefill. Scoped plays submit
asynchronously. Up to two workers per engine schedule sessions by buffer level,
skipping paused and full rings. A session holds a permit through retirement;
the default limit is `R + 1` and explicit limits range from `1` to `2*R + Q`.
Default-engine Seek needs a spare permit while both sessions are alive. Managed
Seek closes first and reopens via `maintain()`, so a single permit suffices.
Stop can supersede a queued Seek. Loop targets at or beyond a known end wrap
to `start + (target - start) % (end - start)` before cursor and decoder handoff.
`stream_usage()` reports permits and PCM ring payload bytes.
Admission rejects empty decoded sources before stealing a voice.

Single-track WAV, FLAC and Vorbis streams with compatible time bases use packet
seeks. Unsupported seeks fall back to sequential decoding with skipped output
frames charged to the same budget. The worker selects the least buffered ready
ring, breaking ties in dispatch order. Sequential skips get lower urgency than
critically low live buffers. Each dispatch produces at most 1024 engine frames.
The budget measures resampled frames, not bytes read or codec packet overhead.

Waiting for a permit or prefill counts towards `max_virtual_ms`. Elapsed-time
voices advance through the wait, including natural EOF. Ready readers skip
buffered frames up to the live cursor or retry when it is outside the window.
Pause freezes the logical clock. Expired requests cannot reactivate a voice.

Each radius group has its own `max_radius_checks` allowance per internal block,
shared by admission, movement and restoration. Overflow defers that group's
movement decisions. Fixed owners can spill into the existing real-slot storage;
checks remain bounded. Local replacement tries the weakest eligible owner first.

`configure_streams` and the first streaming play serialize worker startup on
the control side, outside the registry lock. If a worker fails to start, any
workers created by that attempt are joined before another attempt can begin.
Only a successful manager is retained. Retry configuration to preserve a custom
limit; a play after failed configuration will try the default limit.

`max_event_states` limits registered stateful events. Unregistering releases the
registration slot. Replacing a definition preserves its ID, concurrency group
and existing cooldown history while restarting clip sequencing. Existing voices
keep their old definition. While live instances exceed a new nonzero cap, both
policies reject with `Concurrency`. At the cap `StealOldest` may trade one for
one again. Pending starts use a separate pool of `L` slots.
In managed mode they also count against the shared logical limit. Only at
onset do they compete for concurrency, cooldown and render slots.
`Scheduled` is followed by admission (`Started`), cancellation (`Cancelled`),
or rejection. `active_voices` includes `scheduled_voices`; `total_plays` counts
only admissions. Both immediate and scheduled admissions record cooldown at
`Started`, even if another command steals that slot before mixing. `peak_voices`
includes voices which finish within a single render segment. The late policies are immediate, skip, decoded catch-up at the
current rate and next grid. Policies belong to the individual request. Reusing
a scheduled slot for an immediate play clears its previous late policy.
A pending play never steals ahead of its deadline.

## Mixer transactions and effect identity

Bus effects, sends and global parameter capacity are checked before submission.
Unknown effect/parameter updates return `InvalidValue`. The name-based effect
setter updates the first matching instance. `add_bus_effect_with_id` returns its
insertion index; use `set_bus_effect_param_at` for independent instances.
Custom effects expose editable parameters through `params()` and optionally their
initial values through `param_value()`.

Applying a snapshot publishes one prepared command. Bus/send/effect changes happen
together at a block boundary; a failed enqueue changes neither audio state nor
the control mirror. Snapshot parameters are keyed by effect instance, including
built-in constructor defaults. Absent sends are removed and release their slots.
Existing send gains retain smoothing. Snapshots do not change effect topology;
effects appended after capture retain their current parameter values.
User volume and weighted dB layers live outside snapshots. Parent and Send edges
must form an acyclic graph. Mute and Solo gate post-effect output; delay history,
filter transitions and gain ramps continue to advance.

Each mix layer has its own linear gain envelope on each affected bus. Their
product is clamped once to the range −144 to +24 dB. The engine reserves 64
layer slots including pending commands and releases. Failed submissions return
their slot. A popped layer retires only after its last bus reaches unity.
Managed voices track falling parameter gain through its ramp before threshold action.

In the Rust development branch, a global parameter write carries resolved bus
filter and send updates in the same command. Local overrides affect voices
only. Snapshot recall restores base values under active bindings. Whole-graph
send replacement and recall validate the final topology on the control side;
the renderer keeps ramps by destination and returns the plan for reclamation.
Effect bypass preserves processing and tails. See [mix automation](mixing/MIX_AUTOMATION.md).

Up to four listeners share one source clock. Occlusion is ordered by measurement
frame per emitter and listener slot, without automatic expiry. Position-only
updates reset emitter velocity; use `set_emitter_motion` to submit both. Up to
eight zones share one pre-bus, post-voice return. A dry bus mute need not silence
the wet signal. Use a common parent to gate both paths. Voice scoring and route
notifications include the return and its downstream sends. The renderer retires
replaced zone storage through the garbage queue. See [spatial audio](SPATIAL_AUDIO.md).

Latency compensation is off by default. An opt-in group aligns incoming bus
edges, direct inputs and bypass paths according to fixed post-prepare effect
latency. New or resized lines start with silence. Rejected plans leave the old
graph intact. Each group permits up to 65,536 frames, each plan up to 8 MiB of
delay samples and an engine up to 32 MiB across staging, queued, live and
retired plans. Voice notifications retain the original timeline. Keep rendering
after voices finish to drain delayed samples. Echoes and interaural time
differences remain part of the signal.

Stereo binaural processing is optional. The control thread copies decoded HRIR
coefficients, validates tap and effect-memory budgets and prepares histories for
real slots. A paused voice can retain the old pool until it resumes or stops.
Switching resampling quality preserves source position and changes kernels at a
block boundary. The High table is initialized outside the callback. No external
HRIR files are bundled or read by the renderer.

## Asset loading and budget scope

Cache hits must match the requested loading mode. Conflicts return
`AssetError::LoadModeMismatch`; unload the registry entry or use a different key
to request another mode. Unloading a shadowed name preserves its newer mapping.
Explicit `reload_asset_bytes` replaces a cache revision while retaining its ID.
Use a `BankUpdate` to replace assets and event definitions together. Stale builds,
invalid references and failed validations preserve the prior registry. The budget
must cover overlapping payloads at commit. Staging and decoder scratch can raise
peak RSS before publication. Godot can create empty buses outside this transaction.

`validate_bank_update(&update)` runs the commit checks without publishing.
Commit rechecks under the registry lock. Contradictory selector conditions within one scope
on one clip and loop ranges outside a known asset length are rejected. If the
actual stream ends before the loop is reachable, the worker reports failure.

`diagnose_bank_update` collects field-level findings from the same checks;
a tighter concurrency cap is advisory. Staging errors still come directly from
`load_bytes` and `add_event`. An outdated asset snapshot must be rebuilt.
Neither inspection advances clip selection, consumes registry IDs nor publishes
content. The offline `audio_check --batch` example additionally decodes streams
to EOF, tests explicit condition probes and estimates aggregate session and
decoded-frame demand. These workload assumptions do not change admission or
reserve resources. `validate_stream_budget` checks configuration bounds without
starting workers.

Async cache hits return immediately pollable handles without a decoder job or
payload reservation. A hit consumes a handle until cancellation or polling.
If the cached ID is unloaded or changed to streaming before polling, polling
returns an error. Late worker results never change a cached revision's metadata.
Bank state capacity is checked against all final definitions together.

Async decoding uses two lazily created workers and at most 16 outstanding load
handles per engine. `cancel_asset_load` removes queued work, cooperatively cancels
running work between chunks, and discards completed results. Engine shutdown joins
the pool. Async resampling preserves the original source sample rate. All modes
round the target frame count to nearest with half frames rounded up.

The budget accounts for registered asset payloads, unloaded assets retained by
event/asset references, and queued/running/completed async payloads. Memory inputs
reserve the job slot and encoded bytes before copying. File inputs retain a path
and charge zero encoded payload bytes. Workers reserve PCM staging/final storage
before growing output.
Polling transfers the reservation to the registry under the same budget lock.

This is a payload budget, not a process RSS ceiling: decoder scratch, allocator
overhead, OS thread stacks, streaming ring buffers and external PCM buffer clones
are outside it. Synchronous decoding/resampling still uses temporary storage
before registry admission. Use bounded async loading for large assets and monitor
RSS independently. Cancellation does not interrupt an OS file read in progress.

## Verification

The regression suite checks PCM, not just voice counters: rejected plays preserve
existing audio, last-frame impulses retain their echoes, streaming EOF supplies
silence, different block sizes produce identical ramps, and loop endpoints wrap.
It also covers capacity exhaustion/recovery, atomic snapshots, stale emitters,
event replacement, scheduled cancellation, async cancellation and concurrent Seek.

CI runs workspace tests, strict Clippy and rustdoc, rustfmt, no-default-feature
checks and FFI builds on Windows, Linux and macOS, plus a minimum-Rust core
check and a Linux package assembly check for the ten library crates.
`kokoro-ffi/tests/header.c` is compiled, linked and run against the real C library.
Godot adapter, audio-device and exported-project checks live in the separate
`kokoro-godot` repository and remain host integration tests.

The stress tool records deadline misses and fails when over 1% of measured
callbacks exceed their frame-time budget (allowing host scheduling outliers).
Requested RSS measurements must succeed; Windows calls `GetProcessMemoryInfo`
in-process, and Unix uses `ps`.
RSS and offline timing do not establish hard-realtime guarantees for a device.
