extends Node3D

## Minimal Kokoro demo:
##   Space  - shoot (randomized clips on the SFX bus)
##   F      - play a spatial sound at the moving emitter
##   M      - mute/unmute the Music bus
##   L      - stop all voices
##   R      - restart the looping music

var manager: KokoroAudioManager
var emitter: KokoroAudioEmitter3D
var listener: KokoroAudioListener3D
var camera: Camera3D
var hud: Label
var orbit_time := 0.0
var hud_timer := 0.0
var music_voice := 0

const HUD_FONT_SIZE := 40

func _ready() -> void:
	manager = get_node("/root/AudioManager")

	# Register demo events at runtime.
	var music_event := make_event(
		"Music.Loop",
		["res://audio/music_loop.wav"],
		"Music", true, false, 0, PackedFloat32Array(), 0.7, 1.0, 1, false)
	music_event.streaming = true
	add_rtpc(music_event, "MusicEnergy", 0, 0.0, 1.0, 0.35, 1.0)
	manager.add_event(music_event)
	manager.add_event(make_event(
		"SFX.Shoot",
		["res://audio/shoot_01.wav", "res://audio/shoot_02.wav"],
		"SFX", false, false, 1, PackedFloat32Array([0.5, 0.5]), 0.9, 1.0, 4, true))
	manager.add_event(make_event(
		"SFX.Footstep",
		["res://audio/footstep.wav"],
		"SFX", false, false, 0, PackedFloat32Array(), 0.7, 1.0, 0, false))
	manager.add_event(make_event(
		"SFX.Spatial",
		["res://audio/pickup.wav"],
		"SFX", false, true, 0, PackedFloat32Array(), 0.9, 1.0, 0, false))

	# Bus effects.
	manager.add_limiter_effect("Master", 0.95)
	manager.add_compressor_effect("Master", -14.0, 3.0, 8.0, 150.0)
	manager.add_reverb_effect("Reverb", 0.45, 0.6, 0.18, 1.0, 1.0)
	manager.set_bus_send("SFX", "Reverb", 0.25)
	manager.add_lowpass_effect("SFX", 7000.0, 0.7)
	manager.add_delay_effect("Music", 160.0, 0.2, 0.12)
	manager.add_chorus_effect("Music", 0.4, 3.0, 14.0, 0.2)
	manager.set_bus_effect_param("Music", "delay", "mix", 0.15)

	# Camera + listener.
	camera = Camera3D.new()
	camera.position = Vector3(0.0, 2.0, 6.0)
	camera.rotation_degrees = Vector3(-10.0, 0.0, 0.0)
	add_child(camera)
	camera.current = true
	listener = KokoroAudioListener3D.new()
	camera.add_child(listener)

	# Moving emitter.
	emitter = KokoroAudioEmitter3D.new()
	add_child(emitter)
	emitter.position = Vector3(4.0, 0.0, 0.0)

	# Simple HUD with a readable dark panel and large font.
	var layer := CanvasLayer.new()
	add_child(layer)
	var panel := PanelContainer.new()
	panel.position = Vector2(16, 16)
	panel.mouse_filter = Control.MOUSE_FILTER_IGNORE
	var panel_style := StyleBoxFlat.new()
	panel_style.bg_color = Color(0.0, 0.0, 0.0, 0.55)
	panel_style.set_corner_radius_all(10)
	panel_style.content_margin_left = 20
	panel_style.content_margin_right = 20
	panel_style.content_margin_top = 14
	panel_style.content_margin_bottom = 14
	panel.add_theme_stylebox_override("panel", panel_style)
	layer.add_child(panel)
	hud = Label.new()
	hud.add_theme_font_size_override("font_size", HUD_FONT_SIZE)
	hud.add_theme_color_override("font_color", Color.WHITE)
	hud.add_theme_color_override("font_outline_color", Color(0.0, 0.0, 0.0, 0.9))
	hud.add_theme_constant_override("outline_size", 6)
	hud.mouse_filter = Control.MOUSE_FILTER_IGNORE
	panel.add_child(hud)

	music_voice = manager.play_event("Music.Loop")

	if "--smoke-test" in OS.get_cmdline_user_args():
		_run_smoke_test(music_event)

func _run_smoke_test(music_event: AudioEvent) -> void:
	print("[SMOKE] AudioManager children: ", manager.get_child_count())
	manager.set_rtpc("MusicEnergy", 0.75)
	manager.set_switch("Surface", "Metal")
	manager.set_state("Combat", "Idle")
	manager.save_snapshot("Smoke")
	manager.apply_snapshot("Smoke")
	manager.remove_snapshot("Smoke")
	var voice_fx_ok: bool = manager.add_voice_lowpass_effect(music_voice, 8000.0, 0.7)
	var seek_ok: bool = manager.seek_voice(music_voice, 0.0)
	await get_tree().create_timer(0.4).timeout
	var stats_music: Dictionary = manager.stats()
	print("[SMOKE] after music: ", stats_music)

	var shoot_voice: int = manager.play_event("SFX.Shoot")
	var spatial_voice: int = emitter.play_event("SFX.Spatial")
	print("[SMOKE] shoot_voice=", shoot_voice, " spatial_voice=", spatial_voice)
	await get_tree().create_timer(0.4).timeout
	var stats_sfx: Dictionary = manager.stats()
	print("[SMOKE] after sfx: ", stats_sfx)

	var ok := true
	# Reload an edited definition while its old, single-instance loop is live.
	# The new definition must still count that loop toward its concurrency limit.
	music_event.volume = 0.4
	manager.events.append(music_event)
	if not manager.reload_events():
		ok = false
	var duplicate := manager.play_event("Music.Loop")
	await get_tree().create_timer(0.15).timeout
	var rejected := false
	var notification: Dictionary = manager.poll_voice_event()
	while not notification.is_empty():
		if notification.get("voice") == duplicate and notification.get("reason") == "Concurrency":
			rejected = true
		notification = manager.poll_voice_event()
	if not rejected or manager.stats().get("total_plays") != stats_sfx.get("total_plays"):
		print("[SMOKE] FAIL: reload bypassed Music.Loop concurrency")
		ok = false
	# Changing the policy must affect subsequent requests, proving reload took effect.
	music_event.steal_oldest = true
	if not manager.reload_events():
		ok = false
	var replacement := manager.play_event("Music.Loop")
	await get_tree().create_timer(0.15).timeout
	var after_reload: Dictionary = manager.stats()
	print("[SMOKE] after reload: ", after_reload)
	if replacement <= 0 or int(after_reload.get("stolen_voices", 0)) != 1 or int(after_reload.get("active_voices", 0)) != 1:
		print("[SMOKE] FAIL: updated concurrency policy did not replace the loop")
		ok = false
	for counter in ["dropped_commands", "dropped_notifications", "stream_underruns"]:
		if int(after_reload.get(counter, -1)) != 0:
			print("[SMOKE] FAIL: ", counter, " was nonzero or missing")
			ok = false
	if int(stats_music.get("active_voices", 0)) < 1:
		print("[SMOKE] FAIL: music voice not active")
		ok = false
	if int(stats_music.get("sample_position", 0)) <= 0:
		print("[SMOKE] FAIL: audio clock did not advance")
		ok = false
	if int(stats_sfx.get("total_plays", 0)) < 3:
		print("[SMOKE] FAIL: expected at least 3 plays")
		ok = false
	if shoot_voice <= 0 or spatial_voice <= 0:
		print("[SMOKE] FAIL: play_event returned invalid handle")
		ok = false
	if int(stats_sfx.get("dropped_commands", 0)) != 0:
		print("[SMOKE] FAIL: dropped commands > 0")
		ok = false
	if not voice_fx_ok or not seek_ok:
		print("[SMOKE] FAIL: voice effect or seek failed")
		ok = false
	var actor := manager.create_audio_object()
	var layer := manager.push_mix_state("SFX", -6.0, 5.0)
	if actor == 0 or layer == 0 or not manager.set_object_switch(actor, "Surface", "Metal") or not manager.set_object_rtpc(actor, "Speed", 0.5):
		ok = false
	var instance := manager.post_event("SFX.Footstep", actor, emitter.get_emitter_id())
	await get_tree().create_timer(0.08).timeout
	var scoped_voice := 0
	notification = manager.poll_voice_event()
	while not notification.is_empty():
		if notification.get("instance") == instance and notification.get("kind") == "Started":
			scoped_voice = notification.get("voice", 0)
		notification = manager.poll_voice_event()
	if scoped_voice <= 0:
		print("[SMOKE] FAIL: missing scoped voice notification")
		ok = false
	if instance == 0 or not manager.stop_instance(instance) or not manager.destroy_audio_object(actor) or not manager.pop_mix_state(layer, 5.0):
		ok = false
	if manager.bus_meter("Master").get("rms", 0.0) <= 0.0:
		ok = false
	print("[SMOKE] RESULT: ", "PASS" if ok else "FAIL")

	# Stop the global output stream and give the audio thread a moment to release it.
	manager.shutdown()
	await get_tree().create_timer(0.1).timeout
	get_tree().quit(0 if ok else 1)

func make_event(
	event_name: String,
	clips: Array,
	bus: String,
	looping: bool,
	spatial: bool,
	selection_mode: int,
	weights: PackedFloat32Array,
	volume: float,
	pitch: float,
	max_instances: int,
	steal_oldest: bool
) -> AudioEvent:
	var event := AudioEvent.new()
	event.event_name = event_name
	event.clips = PackedStringArray(clips)
	event.bus = bus
	event.volume = volume
	event.pitch = pitch
	event.looping = looping
	event.selection_mode = selection_mode
	event.clip_weights = weights
	event.spatial = spatial
	event.min_distance = 1.0
	event.max_distance = 24.0
	event.rolloff = 1.0
	event.attenuation_model = 1
	event.priority = 128
	event.max_instances = max_instances
	event.steal_oldest = steal_oldest
	event.fade_in_ms = 5.0
	event.fade_out_ms = 40.0
	event.volume_randomization = 0.15
	event.pitch_randomization = 1.5
	return event

func add_rtpc(
	event: AudioEvent,
	parameter: String,
	target: int,
	input_min: float,
	input_max: float,
	output_min: float,
	output_max: float
) -> void:
	event.rtpc_parameters = PackedStringArray([parameter])
	event.rtpc_targets = PackedInt32Array([target])
	event.rtpc_input_min = PackedFloat32Array([input_min])
	event.rtpc_input_max = PackedFloat32Array([input_max])
	event.rtpc_output_min = PackedFloat32Array([output_min])
	event.rtpc_output_max = PackedFloat32Array([output_max])

func _process(delta: float) -> void:
	orbit_time += delta
	emitter.position = Vector3(cos(orbit_time) * 4.0, 0.0, sin(orbit_time) * 4.0)
	manager.set_rtpc("MusicEnergy", 0.5 + 0.5 * sin(orbit_time))

	hud_timer += delta
	if hud_timer >= 0.2:
		hud_timer = 0.0
		var stats: Dictionary = manager.stats()
		hud.text = (
			"Kokoro Audio Demo\n"
			+ "Space: shoot   F: spatial\n"
			+ "M: mute   L: stop all   R: music\n"
			+ "Voices: %d (peak %d)  Plays: %d\n"
			+ "Audio time: %.2fs  Peak: %.2f\n"
			+ "Music: %s"
		) % [
			stats.get("active_voices", 0),
			stats.get("peak_voices", 0),
			stats.get("total_plays", 0),
			stats.get("audio_time_seconds", 0.0),
			stats.get("master_peak", 0.0),
			"muted" if music_muted else "on",
		]

var music_muted := false

func _unhandled_input(event: InputEvent) -> void:
	var key_event := event as InputEventKey
	if key_event == null or not key_event.pressed or key_event.echo:
		return
	match key_event.keycode:
		KEY_SPACE:
			manager.play_event("SFX.Shoot")
		KEY_F:
			emitter.play_event("SFX.Spatial")
		KEY_M:
			music_muted = not music_muted
			manager.set_bus_mute("Music", music_muted)
		KEY_L:
			manager.stop_all()
		KEY_R:
			music_voice = manager.play_event("Music.Loop")
