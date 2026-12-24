use godot::classes::{AudioServer, AudioStream, AudioStreamPlayer, FileAccess, Node};
use godot::prelude::*;
use kokoro_dsp::{AudioEffect, Biquad, Chorus, Compressor, Delay, Gain, Limiter, Reverb};
use kokoro_engine::{
    ClipDefinition, ConcurrencyMode, ConcurrencySettings, EngineConfig, EngineControl,
    EventDefinition, LoopMode, PlayOptions, RtpcBinding, RtpcTarget, SelectionMode,
    SpatialSettings, create_engine,
};
use kokoro_spatial::{AttenuationModel, SpatialConfig};
use kokoro_types::{AudioConfig, BusId, EmitterId, VoiceHandle};

use crate::audio_event::{AudioBank, AudioEvent};
use crate::audio_stream::MiddlewareAudioStream;

/// Global Kokoro audio manager (autoload name: `AudioManager`).
///
/// Add this node as an autoload named `AudioManager`:
///
/// ```text
/// [autoload]
/// AudioManager="*res://addons/kokoro/audio_manager.gd"  # or the scene with this node
/// ```
///
/// In the editor, assign `events` and/or `banks`. On `_ready()` the manager
/// creates the Kokoro engine, loads all clips and starts the global output
/// stream. Clips are read through `FileAccess`, so exported projects work as
/// long as the audio files are included in the PCK (for example via
/// `Export -> Resources -> Filters to export non-resource files`).
#[derive(GodotClass)]
#[class(base=Node, init)]
pub struct KokoroAudioManager {
    base: Base<Node>,
    /// Events registered on startup.
    #[export]
    #[init(val = Array::new())]
    pub events: Array<Gd<AudioEvent>>,
    /// Banks whose events are registered on startup.
    #[export]
    #[init(val = Array::new())]
    pub banks: Array<Gd<AudioBank>>,
    control: Option<EngineControl>,
    player: Option<Gd<AudioStreamPlayer>>,
    stream: Option<Gd<MiddlewareAudioStream>>,
    retired_emitters: Vec<EmitterId>,
}

struct EventData {
    name: String,
    clips: Vec<String>,
    bus: String,
    volume: f32,
    pitch: f32,
    looping: bool,
    selection: i32,
    weights: Vec<f32>,
    priority: i32,
    max_instances: u32,
    steal_oldest: bool,
    spatial: bool,
    min_distance: f32,
    max_distance: f32,
    rolloff: f32,
    attenuation_model: i32,
    fade_in_ms: f32,
    fade_out_ms: f32,
    volume_randomization: f32,
    pitch_randomization: f32,
    clip_switch_groups: Vec<String>,
    clip_switch_values: Vec<String>,
    clip_state_groups: Vec<String>,
    clip_state_values: Vec<String>,
    rtpc_parameters: Vec<String>,
    rtpc_targets: Vec<i32>,
    rtpc_input_min: Vec<f32>,
    rtpc_input_max: Vec<f32>,
    rtpc_output_min: Vec<f32>,
    rtpc_output_max: Vec<f32>,
    streaming: bool,
    cooldown_ms: f32,
    clip_loop_start_frames: Vec<i32>,
    clip_loop_end_frames: Vec<i32>,
}

#[godot_api]
impl INode for KokoroAudioManager {
    fn ready(&mut self) {
        let mix_rate = AudioServer::singleton().get_mix_rate();
        let sample_rate = if mix_rate.is_finite() && mix_rate >= 8_000.0 {
            mix_rate.round() as u32
        } else {
            48_000
        };
        let audio = AudioConfig {
            sample_rate,
            channels: 2,
            max_block_size: 512,
        };
        let mut config = EngineConfig::new(audio);
        config.max_voices = 128;
        config.max_buses = 64;

        let (control, renderer) = match create_engine(config) {
            Ok(pair) => pair,
            Err(err) => {
                godot_error!("Kokoro: failed to create engine: {err}");
                return;
            }
        };

        let mut stream = MiddlewareAudioStream::new_gd();
        stream.bind_mut().install(renderer);

        let mut player = AudioStreamPlayer::new_alloc();
        let audio_stream: Gd<AudioStream> = stream.clone().upcast();
        player.set_stream(&audio_stream);
        let player_node: Gd<Node> = player.clone().upcast();
        self.base_mut().add_child(&player_node);
        player.play();

        self.control = Some(control);
        self.player = Some(player);
        self.stream = Some(stream);

        godot_print!(
            "Kokoro: engine started at {} Hz, {} ch",
            self.control
                .as_ref()
                .map(|c| c.audio_config().sample_rate)
                .unwrap_or(48_000),
            2
        );

        self.register_all_events();
    }

    fn process(&mut self, _delta: f64) {
        if let Some(control) = &self.control {
            control.maintain();
            while let Some(emitter) = self.retired_emitters.last().copied() {
                match control.destroy_emitter(emitter) {
                    Err(kokoro_engine::EngineError::CommandQueueFull) => break,
                    _ => {
                        self.retired_emitters.pop();
                    }
                }
            }
        }
    }

    fn exit_tree(&mut self) {
        self.release_runtime();
    }
}

#[godot_api]
impl KokoroAudioManager {
    /// Plays an event by name and returns a voice handle (`0` on failure).
    #[func]
    fn play_event(&self, name: GString) -> i64 {
        let Some(control) = &self.control else {
            return 0;
        };
        match control.play_event(&name.to_string()) {
            Ok(handle) => handle.raw() as i64,
            Err(err) => {
                godot_error!("Kokoro: play_event('{}') failed: {err}", name);
                0
            }
        }
    }

    fn attach_voice_effect(&self, voice: i64, effect: Box<dyn AudioEffect>) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        match control.add_voice_effect(VoiceHandle(voice.max(0) as u64), effect) {
            Ok(()) => true,
            Err(err) => {
                godot_error!("Kokoro: add voice effect failed: {err}");
                false
            }
        }
    }

    /// Adds a Gain effect to a specific voice.
    #[func]
    fn add_voice_gain_effect(&self, voice: i64, gain: f32) -> bool {
        self.attach_voice_effect(voice, Box::new(Gain::new(gain)))
    }

    /// Adds a low-pass Biquad effect to a specific voice.
    #[func]
    fn add_voice_lowpass_effect(&self, voice: i64, frequency: f32, q: f32) -> bool {
        self.attach_voice_effect(voice, Box::new(Biquad::low_pass(frequency, q)))
    }

    /// Adds a high-pass Biquad effect to a specific voice.
    #[func]
    fn add_voice_highpass_effect(&self, voice: i64, frequency: f32, q: f32) -> bool {
        self.attach_voice_effect(voice, Box::new(Biquad::high_pass(frequency, q)))
    }

    /// Adds a Delay effect to a specific voice.
    #[func]
    fn add_voice_delay_effect(&self, voice: i64, delay_ms: f32, feedback: f32, mix: f32) -> bool {
        self.attach_voice_effect(voice, Box::new(Delay::new(delay_ms, feedback, mix)))
    }

    /// Adds a Limiter effect to a specific voice.
    #[func]
    fn add_voice_limiter_effect(&self, voice: i64, threshold: f32) -> bool {
        self.attach_voice_effect(voice, Box::new(Limiter::new(threshold)))
    }

    /// Adds a Compressor effect to a specific voice.
    #[func]
    fn add_voice_compressor_effect(
        &self,
        voice: i64,
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
    ) -> bool {
        self.attach_voice_effect(
            voice,
            Box::new(Compressor::new(threshold_db, ratio, attack_ms, release_ms)),
        )
    }

    /// Adds a Reverb effect to a specific voice.
    #[func]
    fn add_voice_reverb_effect(
        &self,
        voice: i64,
        room_size: f32,
        damping: f32,
        wet: f32,
        dry: f32,
        width: f32,
    ) -> bool {
        self.attach_voice_effect(
            voice,
            Box::new(
                Reverb::new(room_size, damping, wet)
                    .with_dry(dry)
                    .with_width(width),
            ),
        )
    }

    /// Adds a Chorus effect to a specific voice.
    #[func]
    fn add_voice_chorus_effect(
        &self,
        voice: i64,
        rate_hz: f32,
        depth_ms: f32,
        delay_ms: f32,
        mix: f32,
    ) -> bool {
        self.attach_voice_effect(
            voice,
            Box::new(Chorus::new(rate_hz, depth_ms, delay_ms, mix)),
        )
    }

    /// Plays an event at a fixed 3D world position.
    #[func]
    fn play_event_at(&self, name: GString, position: Vector3) -> i64 {
        let Some(control) = &self.control else {
            return 0;
        };
        let options = PlayOptions::new().at_position([position.x, position.y, position.z]);
        match control.play_event_with(&name.to_string(), options) {
            Ok(handle) => handle.raw() as i64,
            Err(err) => {
                godot_error!("Kokoro: play_event_at('{}') failed: {err}", name);
                0
            }
        }
    }

    /// Seeks a streaming voice to a position in seconds from its source start.
    #[func]
    fn seek_voice(&self, voice: i64, position_seconds: f32) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        match control.seek_voice(VoiceHandle(voice.max(0) as u64), position_seconds) {
            Ok(()) => true,
            Err(err) => {
                godot_error!("Kokoro: seek_voice failed: {err}");
                false
            }
        }
    }

    /// Schedules an event to start at an absolute sample position.
    #[func]
    fn schedule_event(&self, name: GString, at_sample: i64) -> i64 {
        let Some(control) = &self.control else {
            return 0;
        };
        match control.schedule_event(&name.to_string(), at_sample.max(0) as u64) {
            Ok(handle) => handle.raw() as i64,
            Err(err) => {
                godot_error!("Kokoro: schedule_event('{}') failed: {err}", name);
                0
            }
        }
    }

    /// Plays an event attached to a spatial emitter previously created with
    /// [`AudioManager::create_emitter`].
    #[func]
    pub(crate) fn play_event_from_emitter(&self, name: GString, emitter_id: i64) -> i64 {
        let Some(control) = &self.control else {
            return 0;
        };
        if emitter_id <= 0 {
            godot_error!("Kokoro: play_event_from_emitter expects a positive emitter id");
            return 0;
        }
        let options = PlayOptions::new().on_emitter(EmitterId(emitter_id as u32));
        match control.play_event_with(&name.to_string(), options) {
            Ok(handle) => handle.raw() as i64,
            Err(err) => {
                godot_error!("Kokoro: play_event_from_emitter('{}') failed: {err}", name);
                0
            }
        }
    }

    /// Stops a voice with its event's default fade-out.
    #[func]
    fn stop(&self, voice: i64) {
        if let Some(control) = &self.control {
            let _ = control.stop(VoiceHandle(voice.max(0) as u64));
        }
    }

    /// Stops a voice with a custom fade-out time in milliseconds.
    #[func]
    fn stop_with_fade(&self, voice: i64, fade_ms: f32) {
        if let Some(control) = &self.control
            && let Err(err) = control.stop_with_fade(VoiceHandle(voice.max(0) as u64), fade_ms)
        {
            godot_error!("Kokoro: stop_with_fade failed: {err}");
        }
    }

    /// Stops all active voices.
    #[func]
    fn stop_all(&self) {
        if let Some(control) = &self.control {
            let _ = control.stop_all();
        }
    }

    /// Pauses a voice.
    #[func]
    fn pause(&self, voice: i64) {
        if let Some(control) = &self.control {
            let _ = control.pause(VoiceHandle(voice.max(0) as u64));
        }
    }

    /// Resumes a paused voice.
    #[func]
    fn resume(&self, voice: i64) {
        if let Some(control) = &self.control {
            let _ = control.resume(VoiceHandle(voice.max(0) as u64));
        }
    }

    /// Sets a voice's user volume.
    #[func]
    fn set_voice_volume(&self, voice: i64, volume: f32) {
        if let Some(control) = &self.control {
            let _ = control.set_voice_volume(VoiceHandle(voice.max(0) as u64), volume);
        }
    }

    /// Sets a voice's pitch multiplier.
    #[func]
    fn set_voice_pitch(&self, voice: i64, pitch: f32) {
        if let Some(control) = &self.control {
            let _ = control.set_voice_pitch(VoiceHandle(voice.max(0) as u64), pitch);
        }
    }

    /// Moves a voice to a fixed world-space position.
    #[func]
    fn set_voice_position(&self, voice: i64, position: Vector3) {
        if let Some(control) = &self.control {
            let _ = control.set_voice_position(
                VoiceHandle(voice.max(0) as u64),
                [position.x, position.y, position.z],
            );
        }
    }

    /// Sets a bus's volume by name. The bus is created on demand.
    #[func]
    fn set_bus_volume(&self, bus: GString, volume: f32) {
        let name = bus.to_string();
        let Some(bus_id) = self.ensure_bus(&name) else {
            return;
        };
        if let Some(control) = &self.control
            && let Err(err) = control.set_bus_volume(bus_id, volume)
        {
            godot_error!("Kokoro: set_bus_volume('{name}') failed: {err}");
        }
    }

    /// Mutes or unmutes a bus by name.
    #[func]
    fn set_bus_mute(&self, bus: GString, muted: bool) {
        let name = bus.to_string();
        let Some(bus_id) = self.ensure_bus(&name) else {
            return;
        };
        if let Some(control) = &self.control {
            let _ = control.set_bus_mute(bus_id, muted);
        }
    }

    /// Solos or unsolos a bus by name.
    #[func]
    fn set_bus_solo(&self, bus: GString, solo: bool) {
        let name = bus.to_string();
        let Some(bus_id) = self.ensure_bus(&name) else {
            return;
        };
        if let Some(control) = &self.control {
            let _ = control.set_bus_solo(bus_id, solo);
        }
    }

    /// Adds or updates a post-fader send between two buses by name.
    ///
    /// Return buses should be created before the buses that send to them; when
    /// both names are new, the target bus is created first.
    #[func]
    fn set_bus_send(&self, source: GString, target: GString, gain: f32) {
        let source_name = source.to_string();
        let target_name = target.to_string();
        let Some(target_id) = self.ensure_bus(&target_name) else {
            return;
        };
        let Some(source_id) = self.ensure_bus(&source_name) else {
            return;
        };
        if let Some(control) = &self.control
            && let Err(err) = control.set_bus_send(source_id, target_id, gain)
        {
            godot_error!("Kokoro: set_bus_send('{source_name}', '{target_name}') failed: {err}");
        }
    }

    /// Saves the current bus volumes/mute/solo and send gains as a named snapshot.
    #[func]
    fn save_snapshot(&self, name: GString) {
        if let Some(control) = &self.control
            && let Err(err) = control.save_snapshot(&name.to_string())
        {
            godot_error!("Kokoro: save_snapshot('{name}') failed: {err}");
        }
    }

    /// Applies a previously saved snapshot by name.
    #[func]
    fn apply_snapshot(&self, name: GString) {
        if let Some(control) = &self.control
            && let Err(err) = control.apply_snapshot(&name.to_string())
        {
            godot_error!("Kokoro: apply_snapshot('{name}') failed: {err}");
        }
    }

    /// Removes a saved snapshot by name.
    #[func]
    fn remove_snapshot(&self, name: GString) {
        if let Some(control) = &self.control {
            control.remove_snapshot(&name.to_string());
        }
    }

    /// Sets a global RTPC (real-time parameter) value.
    #[func]
    fn set_rtpc(&self, name: GString, value: f32) {
        if let Some(control) = &self.control
            && let Err(err) = control.set_rtpc(&name.to_string(), value)
        {
            godot_error!("Kokoro: set_rtpc('{name}') failed: {err}");
        }
    }

    /// Sets the active value of a global switch group.
    #[func]
    fn set_switch(&self, group: GString, switch_value: GString) {
        if let Some(control) = &self.control
            && let Err(err) = control.set_switch(&group.to_string(), &switch_value.to_string())
        {
            godot_error!("Kokoro: set_switch('{group}') failed: {err}");
        }
    }

    /// Sets the active value of a global state group.
    #[func]
    fn set_state(&self, group: GString, state: GString) {
        if let Some(control) = &self.control
            && let Err(err) = control.set_state(&group.to_string(), &state.to_string())
        {
            godot_error!("Kokoro: set_state('{group}') failed: {err}");
        }
    }

    /// Allocates a new spatial emitter id.
    #[func]
    pub(crate) fn create_emitter(&self) -> i64 {
        let Some(control) = &self.control else {
            return 0;
        };
        match control.create_emitter() {
            Ok(id) => id.0 as i64,
            Err(err) => {
                godot_error!("Kokoro: create_emitter failed: {err}");
                0
            }
        }
    }

    /// Releases an emitter owned by a scene node.
    #[func]
    pub(crate) fn destroy_emitter(&mut self, emitter: i64) {
        let emitter = EmitterId(emitter as u32);
        if let Some(control) = &self.control {
            match control.destroy_emitter(emitter) {
                Err(kokoro_engine::EngineError::CommandQueueFull) => {
                    self.retired_emitters.push(emitter)
                }
                Err(err) => godot_error!("Kokoro: destroy_emitter failed: {err}"),
                Ok(()) => {}
            }
        }
    }

    /// Updates an emitter's world-space position.
    #[func]
    pub(crate) fn set_emitter_position(&self, emitter: i64, position: Vector3) {
        if let Some(control) = &self.control {
            let _ = control.set_emitter_position(
                EmitterId(emitter.max(0) as u32),
                [position.x, position.y, position.z],
            );
        }
    }

    /// Updates the listener pose (used for spatialization).
    #[func]
    pub(crate) fn set_listener(&self, position: Vector3, forward: Vector3, up: Vector3) {
        if let Some(control) = &self.control {
            let _ = control.set_listener_pose(
                [position.x, position.y, position.z],
                [forward.x, forward.y, forward.z],
                [up.x, up.y, up.z],
            );
        }
    }

    /// Current audio clock in seconds.
    #[func]
    fn audio_time_seconds(&self) -> f64 {
        self.control
            .as_ref()
            .map(|control| control.audio_time_seconds())
            .unwrap_or(0.0)
    }

    /// Returns a dictionary with runtime statistics for debug overlays.
    #[func]
    fn stats(&self) -> VarDictionary {
        let mut dict = VarDictionary::new();
        let Some(control) = &self.control else {
            return dict;
        };
        let stats = control.stats();
        dict.set("active_voices", stats.active_voices as i64);
        dict.set("peak_voices", stats.peak_voices as i64);
        dict.set("total_plays", stats.total_plays as i64);
        dict.set("completed_voices", stats.completed_voices as i64);
        dict.set("stolen_voices", stats.stolen_voices as i64);
        dict.set("rejected_plays", stats.rejected_plays as i64);
        dict.set("dropped_commands", stats.dropped_commands as i64);
        dict.set("dropped_notifications", stats.dropped_notifications as i64);
        dict.set("stream_underruns", stats.stream_underruns as i64);
        dict.set("commands_processed", stats.commands_processed as i64);
        dict.set("sample_position", stats.sample_position as i64);
        dict.set("audio_time_seconds", stats.audio_time_seconds);
        dict.set("master_peak", stats.master_peak as f64);
        dict
    }

    /// Adds a smoothed linear gain effect to a bus.
    #[func]
    fn add_gain_effect(&self, bus: GString, gain: f32) {
        let name = bus.to_string();
        self.add_effect(&name, Box::new(Gain::new(gain)));
    }

    /// Adds a low-pass biquad filter to a bus.
    #[func]
    fn add_lowpass_effect(&self, bus: GString, frequency: f32, q: f32) {
        let name = bus.to_string();
        self.add_effect(&name, Box::new(Biquad::low_pass(frequency, q)));
    }

    /// Adds a high-pass biquad filter to a bus.
    #[func]
    fn add_highpass_effect(&self, bus: GString, frequency: f32, q: f32) {
        let name = bus.to_string();
        self.add_effect(&name, Box::new(Biquad::high_pass(frequency, q)));
    }

    /// Adds a feedback delay effect to a bus.
    #[func]
    fn add_delay_effect(&self, bus: GString, delay_ms: f32, feedback: f32, mix: f32) {
        let name = bus.to_string();
        self.add_effect(&name, Box::new(Delay::new(delay_ms, feedback, mix)));
    }

    /// Adds a peak limiter to a bus.
    #[func]
    fn add_limiter_effect(&self, bus: GString, threshold: f32) {
        let name = bus.to_string();
        self.add_effect(&name, Box::new(Limiter::new(threshold)));
    }

    /// Adds a stereo-linked compressor to a bus.
    #[func]
    fn add_compressor_effect(
        &self,
        bus: GString,
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
    ) {
        let name = bus.to_string();
        self.add_effect(
            &name,
            Box::new(Compressor::new(threshold_db, ratio, attack_ms, release_ms)),
        );
    }

    /// Adds a Freeverb-style reverb to a bus.
    #[func]
    fn add_reverb_effect(
        &self,
        bus: GString,
        room_size: f32,
        damping: f32,
        wet: f32,
        dry: f32,
        width: f32,
    ) {
        let name = bus.to_string();
        self.add_effect(
            &name,
            Box::new(
                Reverb::new(room_size, damping, wet)
                    .with_dry(dry)
                    .with_width(width),
            ),
        );
    }

    /// Adds a modulated-delay chorus to a bus.
    #[func]
    fn add_chorus_effect(
        &self,
        bus: GString,
        rate_hz: f32,
        depth_ms: f32,
        delay_ms: f32,
        mix: f32,
    ) {
        let name = bus.to_string();
        self.add_effect(
            &name,
            Box::new(Chorus::new(rate_hz, depth_ms, delay_ms, mix)),
        );
    }

    /// Updates a parameter of an effect on a bus at runtime.
    ///
    /// `effect_name` matches `AudioEffect::name` (`"gain"`, `"lowpass"`,
    /// `"compressor"`, `"reverb"`, `"chorus"`, ...).
    #[func]
    fn set_bus_effect_param(
        &self,
        bus: GString,
        effect_name: GString,
        param_name: GString,
        value: f32,
    ) {
        let name = bus.to_string();
        let Some(bus_id) = self.ensure_bus(&name) else {
            return;
        };
        let Some(control) = &self.control else {
            return;
        };
        if let Err(err) = control.set_bus_effect_param(
            bus_id,
            &effect_name.to_string(),
            &param_name.to_string(),
            value,
        ) {
            godot_error!("Kokoro: set_bus_effect_param('{name}') failed: {err}");
        }
    }

    /// Updates a specific effect instance by its insertion index.
    #[func]
    fn set_bus_effect_param_at(
        &self,
        bus: GString,
        index: i64,
        param: GString,
        value: f32,
    ) -> bool {
        let Some(bus) = self.ensure_bus(&bus.to_string()) else {
            return false;
        };
        let Some(control) = &self.control else {
            return false;
        };
        if index < 0 {
            return false;
        }
        match control.set_bus_effect_param_at(bus, index as usize, &param.to_string(), value) {
            Ok(()) => true,
            Err(err) => {
                godot_error!("Kokoro: set_bus_effect_param_at failed: {err}");
                false
            }
        }
    }

    /// Returns one playback/execution notification, or an empty dictionary.
    #[func]
    fn poll_voice_event(&self) -> VarDictionary {
        let mut result = VarDictionary::new();
        if let Some(event) = self
            .control
            .as_ref()
            .and_then(EngineControl::poll_voice_event)
        {
            result.set("voice", event.handle.raw() as i64);
            result.set("kind", format!("{:?}", event.kind));
            if let Some(reason) = event.reason {
                result.set("reason", format!("{reason:?}"));
            }
        }
        result
    }

    /// Removes a send without implicitly creating either bus.
    #[func]
    fn remove_bus_send(&self, source: GString, target: GString) -> bool {
        let Some(control) = &self.control else {
            return false;
        };
        let (Some(source), Some(target)) = (
            control.bus_id(&source.to_string()),
            control.bus_id(&target.to_string()),
        ) else {
            return false;
        };
        control.remove_bus_send(source, target).is_ok()
    }

    /// Registers a single [`AudioEvent`] immediately. Useful when events are
    /// created in GDScript or loaded at runtime.
    #[func]
    fn add_event(&mut self, event: Gd<AudioEvent>) {
        self.register_event_resource(&event);
    }

    /// Stops the global output stream and releases the engine control.
    ///
    /// This is called automatically from `_exit_tree`. Calling it one frame
    /// before quitting avoids Godot's "leaked ObjectDB instance" warning for
    /// an active `AudioStreamPlayback` at shutdown.
    #[func]
    fn shutdown(&mut self) {
        self.release_runtime();
    }

    /// Registers the exported `events` and all `banks` at runtime. Can also be
    /// called manually after adding a resource in code.
    #[func]
    fn reload_events(&mut self) {
        self.register_all_events();
    }
}

impl KokoroAudioManager {
    fn release_runtime(&mut self) {
        if let Some(player) = &mut self.player {
            player.stop();
            player.set_stream(Gd::<AudioStream>::null_arg());
        }
        if let Some(control) = &self.control {
            let _ = control.stop_all_with_fade(0.0);
        }
        self.player = None;
        self.stream = None;
        self.control = None;
        self.retired_emitters.clear();
    }

    fn add_effect(&self, bus: &str, effect: Box<dyn kokoro_dsp::AudioEffect>) {
        let Some(control) = &self.control else {
            return;
        };
        let Some(bus_id) = self.ensure_bus(bus) else {
            return;
        };
        if let Err(err) = control.add_bus_effect(bus_id, effect) {
            godot_error!("Kokoro: add_effect('{bus}') failed: {err}");
        }
    }

    fn ensure_bus(&self, name: &str) -> Option<BusId> {
        if name.is_empty() || name == "Master" {
            return Some(BusId::MASTER);
        }
        let control = self.control.as_ref()?;
        if let Some(id) = control.bus_id(name) {
            return Some(id);
        }
        match control.create_bus(name, None) {
            Ok(id) => Some(id),
            Err(err) => {
                godot_error!("Kokoro: failed to create bus '{name}': {err}");
                None
            }
        }
    }

    fn register_all_events(&self) {
        let direct_events: Vec<Gd<AudioEvent>> = self.events.iter_shared().collect();
        for event in &direct_events {
            self.register_event_resource(event);
        }
        let banks: Vec<Gd<AudioBank>> = self.banks.iter_shared().collect();
        for bank in &banks {
            let bank_events: Vec<Gd<AudioEvent>> = bank.bind().events.iter_shared().collect();
            for event in &bank_events {
                self.register_event_resource(event);
            }
        }
    }

    fn register_event_resource(&self, event: &Gd<AudioEvent>) {
        let data = {
            let event = event.bind();
            EventData {
                name: event.event_name.to_string(),
                clips: event
                    .clips
                    .as_slice()
                    .iter()
                    .map(|path| path.to_string())
                    .collect(),
                bus: event.bus.to_string(),
                volume: event.volume,
                pitch: event.pitch,
                looping: event.looping,
                selection: event.selection_mode,
                weights: event.clip_weights.as_slice().to_vec(),
                priority: event.priority,
                max_instances: event.max_instances.max(0) as u32,
                steal_oldest: event.steal_oldest,
                spatial: event.spatial,
                min_distance: event.min_distance,
                max_distance: event.max_distance,
                rolloff: event.rolloff,
                attenuation_model: event.attenuation_model,
                fade_in_ms: event.fade_in_ms,
                fade_out_ms: event.fade_out_ms,
                volume_randomization: event.volume_randomization,
                pitch_randomization: event.pitch_randomization,
                clip_switch_groups: event
                    .clip_switch_groups
                    .as_slice()
                    .iter()
                    .map(|value| value.to_string())
                    .collect(),
                clip_switch_values: event
                    .clip_switch_values
                    .as_slice()
                    .iter()
                    .map(|value| value.to_string())
                    .collect(),
                clip_state_groups: event
                    .clip_state_groups
                    .as_slice()
                    .iter()
                    .map(|value| value.to_string())
                    .collect(),
                clip_state_values: event
                    .clip_state_values
                    .as_slice()
                    .iter()
                    .map(|value| value.to_string())
                    .collect(),
                rtpc_parameters: event
                    .rtpc_parameters
                    .as_slice()
                    .iter()
                    .map(|value| value.to_string())
                    .collect(),
                rtpc_targets: event.rtpc_targets.as_slice().to_vec(),
                rtpc_input_min: event.rtpc_input_min.as_slice().to_vec(),
                rtpc_input_max: event.rtpc_input_max.as_slice().to_vec(),
                rtpc_output_min: event.rtpc_output_min.as_slice().to_vec(),
                rtpc_output_max: event.rtpc_output_max.as_slice().to_vec(),
                streaming: event.streaming,
                cooldown_ms: event.cooldown_ms,
                clip_loop_start_frames: event.clip_loop_start_frames.as_slice().to_vec(),
                clip_loop_end_frames: event.clip_loop_end_frames.as_slice().to_vec(),
            }
        };

        if data.name.is_empty() {
            godot_error!("Kokoro: AudioEvent has an empty event_name; skipping");
            return;
        }
        let Some(control) = &self.control else {
            return;
        };

        let mut clips = Vec::new();
        for (index, path) in data.clips.iter().enumerate() {
            if !FileAccess::file_exists(path) {
                godot_error!(
                    "Kokoro: event '{}' clip '{}' not found (is it included in the export?)",
                    data.name,
                    path
                );
                continue;
            }
            let bytes = FileAccess::get_file_as_bytes(path);
            if bytes.is_empty() {
                godot_error!(
                    "Kokoro: event '{}' clip '{}' is empty or unreadable",
                    data.name,
                    path
                );
                continue;
            }
            let extension = path.rsplit_once('.').map(|(_, ext)| ext.to_string());
            if let Some(id) = control.asset_id(path)
                && control
                    .asset(id)
                    .is_some_and(|asset| asset.is_streaming() != data.streaming)
            {
                control.unload_asset(id);
            }
            let load_result = if data.streaming {
                control.load_asset_bytes_streaming(path, bytes.as_slice(), extension.as_deref())
            } else {
                control.load_asset_bytes(path, bytes.as_slice(), extension.as_deref())
            };
            let asset_id = match load_result {
                Ok(id) => id,
                Err(err) => {
                    godot_error!("Kokoro: failed to decode clip '{}': {err}", path);
                    continue;
                }
            };
            let Some(asset) = control.asset(asset_id) else {
                continue;
            };
            let mut clip = ClipDefinition::new(asset);
            clip.weight = data.weights.get(index).copied().unwrap_or(1.0);
            if let (Some(group), Some(value)) = (
                data.clip_switch_groups.get(index),
                data.clip_switch_values.get(index),
            ) && !group.is_empty()
                && !value.is_empty()
            {
                clip = clip.with_switch(group.clone(), value.clone());
            }
            if let (Some(group), Some(value)) = (
                data.clip_state_groups.get(index),
                data.clip_state_values.get(index),
            ) && !group.is_empty()
                && !value.is_empty()
            {
                clip = clip.with_state(group.clone(), value.clone());
            }
            let loop_start = data
                .clip_loop_start_frames
                .get(index)
                .copied()
                .unwrap_or(0)
                .max(0) as u64;
            let loop_end = data.clip_loop_end_frames.get(index).copied().unwrap_or(0);
            if loop_start > 0 || loop_end > 0 {
                clip = clip.with_loop_region(
                    loop_start,
                    if loop_end > 0 {
                        Some(loop_end as u64)
                    } else {
                        None
                    },
                );
            }
            clips.push(clip);
        }
        if clips.is_empty() {
            godot_error!(
                "Kokoro: event '{}' has no usable clips; skipping",
                data.name
            );
            return;
        }

        let Some(bus) = self.ensure_bus(&data.bus) else {
            return;
        };
        let mut definition = EventDefinition::new(data.name.clone(), bus);
        definition.clips = clips;
        for index in 0..data.rtpc_parameters.len() {
            let target = match data.rtpc_targets.get(index).copied().unwrap_or(0) {
                1 => RtpcTarget::Pitch,
                2 => RtpcTarget::Pan,
                _ => RtpcTarget::Gain,
            };
            definition.add_rtpc_binding(RtpcBinding::new(
                data.rtpc_parameters[index].clone(),
                target,
                data.rtpc_input_min.get(index).copied().unwrap_or(0.0),
                data.rtpc_input_max.get(index).copied().unwrap_or(1.0),
                data.rtpc_output_min.get(index).copied().unwrap_or(0.0),
                data.rtpc_output_max.get(index).copied().unwrap_or(1.0),
            ));
        }
        definition.volume = data.volume;
        definition.pitch = data.pitch;
        definition.loop_mode = if data.looping {
            LoopMode::Loop
        } else {
            LoopMode::Once
        };
        definition.selection = match data.selection {
            0 => SelectionMode::Single,
            2 => SelectionMode::WeightedRandom,
            3 => SelectionMode::Sequential,
            4 => SelectionMode::Shuffle,
            _ => SelectionMode::Random,
        };
        definition.priority = data.priority.clamp(0, 255) as u8;
        definition.concurrency = ConcurrencySettings {
            max_instances: data.max_instances,
            mode: if data.steal_oldest {
                ConcurrencyMode::StealOldest
            } else {
                ConcurrencyMode::Reject
            },
        };
        if data.spatial {
            let attenuation = match data.attenuation_model {
                1 => AttenuationModel::Linear,
                2 => AttenuationModel::Exponential {
                    rolloff: data.rolloff,
                },
                3 => AttenuationModel::None,
                _ => AttenuationModel::InverseDistance {
                    rolloff: data.rolloff,
                },
            };
            definition.spatial = SpatialSettings {
                enabled: true,
                config: SpatialConfig {
                    min_distance: data.min_distance,
                    max_distance: data.max_distance,
                    attenuation,
                    gain: 1.0,
                },
            };
        }
        definition.fade_in_ms = data.fade_in_ms;
        definition.fade_out_ms = data.fade_out_ms;
        definition.volume_randomization = data.volume_randomization;
        definition.pitch_randomization = data.pitch_randomization;
        definition.cooldown_ms = data.cooldown_ms;

        match control.replace_event(definition) {
            Ok(id) => godot_print!("Kokoro: registered event '{}' ({id:?})", data.name),
            Err(err) => godot_error!("Kokoro: failed to register event '{}': {err}", data.name),
        }
    }
}
