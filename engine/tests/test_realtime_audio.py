import contextlib
import io
import json
import math
import sys
import threading
import types
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import numpy as np
import soundfile as sf

with contextlib.redirect_stdout(io.StringIO()):
    import server
    import soundpad
    import vad_filter


class _ActiveStream:
    def __init__(self, active: bool = True):
        self.active = active
        self.started = False
        self.stopped = False
        self.closed = False

    def start(self):
        self.started = True

    def stop(self):
        self.stopped = True
        self.active = False

    def close(self):
        self.closed = True
        self.active = False


class RealtimeAudioTests(unittest.TestCase):
    @staticmethod
    def fake_sd():
        devices = [
            dict(name="USB Mic", hostapi=0, max_input_channels=1,
                 max_output_channels=0, default_samplerate=48000),
            dict(name="CABLE Input", hostapi=0, max_input_channels=0,
                 max_output_channels=2, default_samplerate=48000),
            dict(name="Speakers", hostapi=0, max_input_channels=0,
                 max_output_channels=2, default_samplerate=48000),
        ]

        def open_stream(**kwargs):
            stream = _ActiveStream()
            stream.callback = kwargs["callback"]
            return stream

        return types.SimpleNamespace(
            _terminate=lambda: None, _initialize=lambda: None,
            query_hostapis=lambda: [{"name": "Windows WASAPI"}],
            query_devices=lambda idx=None: devices if idx is None else devices[idx],
            InputStream=open_stream, OutputStream=open_stream,
        )

    def test_fast_probe_invalidates_changed_driver_missing_module_and_torch_binary(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "lib").mkdir()
            source = root / "__init__.py"
            source.write_text("")
            (root / "version.py").write_text("version = 1")
            binary = root / "lib" / "torch_cuda.dll"
            binary.write_bytes(b"1")
            spec = types.SimpleNamespace(origin=str(source))
            with patch("importlib.util.find_spec", return_value=spec) as find, \
                    patch.object(server, "_display_drivers", return_value=["driver1"]) as driver:
                first = server._runtime_fingerprint()
                self.assertIsNotNone(first)
                self.assertEqual(first, server._runtime_fingerprint())
                driver.return_value = ["driver2"]
                self.assertNotEqual(first, server._runtime_fingerprint())
                driver.return_value = ["driver1"]
                binary.write_bytes(b"changed")
                self.assertNotEqual(first, server._runtime_fingerprint())
                find.return_value = None
                self.assertIsNone(server._runtime_fingerprint())
                find.return_value = spec
                driver.side_effect = OSError("registry unavailable")
                self.assertIsNone(server._runtime_fingerprint())

    def test_fast_probe_invalidates_rocm_sdk_dll_and_reuse_overlay(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            torch_dir = root / "torch"
            (torch_dir / "lib").mkdir(parents=True)
            (torch_dir / "__init__.py").write_text("")
            (torch_dir / "version.py").write_text("v=1")
            (torch_dir / "lib" / "torch_hip.dll").write_bytes(b"a")

            rocm_dir = root / "_rocm_sdk_core"
            (rocm_dir / "bin").mkdir(parents=True)
            (rocm_dir / "__init__.py").write_text("")
            rocm_dll = rocm_dir / "bin" / "amdhip64_7.dll"
            rocm_dll.write_bytes(b"hip-v1")

            site = root / "Lib" / "site-packages"
            site.mkdir(parents=True)
            (root / "pyvenv.cfg").write_text("home = .\n")
            overlay = site / "sitecustomize.py"
            overlay.write_text("# v1\n")

            def fake_find(name):
                if name == "_rocm_sdk_core":
                    return types.SimpleNamespace(origin=str(rocm_dir / "__init__.py"))
                if name in ("_rocm_sdk_libraries", "rocm_bootstrap"):
                    return None
                return types.SimpleNamespace(origin=str(torch_dir / "__init__.py"))

            with patch("importlib.util.find_spec", side_effect=fake_find), \
                 patch.object(server.sys, "prefix", str(root)), \
                 patch.object(server, "_display_drivers", return_value=["driver1"]):
                base = server._runtime_fingerprint()
                self.assertIsNotNone(base)
                rocm_dll.write_bytes(b"hip-v2-longer")
                after_rocm = server._runtime_fingerprint()
                self.assertNotEqual(base, after_rocm)
                overlay.write_text("# v2 changed\n")
                self.assertNotEqual(after_rocm, server._runtime_fingerprint())

    def test_hot_swap_is_atomic_and_old_callbacks_cannot_submit(self):
        sd = self.fake_sd()
        sd.query_devices().append(dict(sd.query_devices(0), name="PICO", default_samplerate=44100))
        engine = server.RealtimeAudioEngine()
        events = []
        with (patch.dict(sys.modules, {"sounddevice": sd}), patch.object(server, "emit", side_effect=events.append)):
            try:
                engine.start({"request_id": 1})
                worker, old, out, gate = engine._voice_worker, engine._in_stream, engine._out_stream, engine._gate
                rebind = lambda req, kind, name: engine.rebind_audio({
                    "previous_request_id": req - 1, "request_id": req, "device": kind, "name": name,
                })
                rebind(2, "input", "PICO")
                self.assertEqual(engine._input_sr, 44100)
                self.assertTrue(old.closed)
                self.assertIsNot(gate, engine._gate)
                self.assertIs(out, engine._out_stream)
                self.assertIs(worker, engine._voice_worker)
                old.callback(np.ones((80, 1), dtype=np.float32), 80, None, None)
                self.assertEqual(worker.sequence, 0)
                current = engine._in_stream
                with patch.object(sd, "InputStream", side_effect=OSError("busy")):
                    rebind(3, "input", "USB Mic")
                self.assertTrue(engine.running and current.active)
                self.assertIs(engine._in_stream, current)
                self.assertTrue(any(e["type"] == "audio_rebind_failed" and e["request_id"] == 3
                                    and not e["refresh"] for e in events))
                rebind(4, "input", "missing")
                self.assertIs(engine._in_stream, current)
                self.assertTrue(any(e["type"] == "audio_rebind_failed" and e["refresh"] for e in events))
                rebind(2, "input", "USB Mic")
                self.assertEqual(engine._request_id, 4)
                engine.device_lost(worker, "input", 1)
                self.assertTrue(engine.running)
                before = engine._out_buf
                rebind(5, "monitor", None)
                self.assertIsNone(engine._mon_stream)
                rebind(6, "monitor", "Speakers")
                self.assertIsNotNone(engine._mon_stream)
                self.assertIs(engine._out_stream, out)
                self.assertIs(before, engine._out_buf)
                self.assertIs(engine._in_stream, current)
                self.assertEqual([e["request_id"] for e in events if e["type"] == "audio_rebound"], [2, 5, 6])
                worker.model_ready = True
                for request in (7, 8, 9):
                    engine.device_lost(worker, "input", request - 1)
                    self.assertFalse(worker.stopped.is_set())
                    rebind(request, "input", "USB Mic")
                    self.assertTrue(engine.running)
                    self.assertIs(engine._voice_worker, worker)
            finally:
                engine.stop(10)

    def test_active_monitor_without_callbacks_finishes_100ms_clip_and_rapid_replacements(self):
        engine = server.RealtimeAudioEngine()
        engine._request_id, engine.running = 72, True
        engine._out_stream = _ActiveStream()
        engine._mon_stream = _ActiveStream()
        worker = engine._voice_worker = server.VoiceWorker(engine, None)
        events = []
        with TemporaryDirectory() as temp, patch.object(server, "emit", side_effect=events.append):
            path = Path(temp) / "100ms.wav"
            sf.write(path, np.full(4800, .25, dtype=np.float32), 48000)
            block = np.zeros((480, 2), dtype=np.float32)
            for playback in range(1, 302, 2):
                engine.play_sfx(path, playback_id=playback, monitor=True)
                engine.play_sfx(path, playback_id=playback + 1, monitor=True)
                engine.soundpad.finish_track(monitor=True, playback_id=playback)
                for _ in range(11):
                    engine._on_output(block, len(block), None, None)
                self.assertIsNotNone(engine.soundpad.current_path)
                engine._last_callback["monitor"] = server.time.monotonic() - 2.5
                worker.last_metrics = 0
                worker.emit_metrics(-30, False, 0)
                self.assertIsNone(engine.soundpad.current_path)
                self.assertIsNone(worker._lost_device(server.time.monotonic()))
                worker.last_metrics = 0
                worker.emit_metrics(-30, False, 0)
        self.assertTrue(engine.running and engine._out_stream.active)
        finished = [(e["request_id"], e["sfx_playback_id"]) for e in events if e["type"] == "sfx_finished"]
        self.assertEqual(finished, [(72, i) for i in range(2, 303, 2)])

    def test_watchdog_completes_while_inference_is_blocked_and_monitor_recovers(self):
        engine = server.RealtimeAudioEngine()
        engine._request_id, engine.running = 91, True
        engine._out_stream, engine._mon_stream = _ActiveStream(), _ActiveStream()
        worker = engine._voice_worker = server.VoiceWorker(engine, None)
        events = []
        done = threading.Event()

        def collect(event):
            events.append(event)
            if event["type"] == "sfx_finished":
                done.set()

        with TemporaryDirectory() as tmp, patch.object(server, "emit", side_effect=collect):
            path = Path(tmp) / "short.wav"
            sf.write(path, np.full(4800, .2, dtype=np.float32), 48000)
            block = np.zeros((4800, 2), dtype=np.float32)
            engine.play_sfx(path, playback_id=1, monitor=True)
            engine._last_callback["monitor"] = server.time.monotonic() - 2.5
            engine._on_output(block, len(block), None, None)
            engine._on_output(block, len(block), None, None)
            watch = threading.Thread(target=worker.watch_streams)
            watch.start()
            try:
                # Deliberately never start the metrics / inference loop.
                self.assertTrue(done.wait(1.0))
                self.assertTrue(worker.monitor_stalled)
                self.assertTrue(engine.running)
            finally:
                worker.stopped.set()
                watch.join(2)
            self.assertFalse(watch.is_alive())
            self.assertEqual([e["sfx_playback_id"] for e in events if e["type"] == "sfx_finished"], [1])

    def test_five_minutes_of_repeated_clips_with_monitor_gaps(self):
        engine = server.RealtimeAudioEngine()
        engine._request_id, engine.running = 92, True
        engine._out_stream, engine._mon_stream = _ActiveStream(), _ActiveStream()
        worker = engine._voice_worker = server.VoiceWorker(engine, None)
        events = []
        with TemporaryDirectory() as tmp, patch.object(server, "emit", side_effect=events.append):
            path = Path(tmp) / "short.wav"
            sf.write(path, np.full(4800, .2, dtype=np.float32), 48000)
            block = np.zeros((4800, 2), dtype=np.float32)
            for playback in range(1, 3001):
                engine.play_sfx(path, playback_id=playback, monitor=True)
                engine._on_output(block, len(block), None, None)
                self.assertTrue(np.any(block))
                engine._on_output(block, len(block), None, None)
                engine._last_callback["monitor"] = server.time.monotonic() - 2.5
                if playback % 7:
                    engine._on_monitor(block, len(block), None, None)
                    engine._on_monitor(block, len(block), None, None)
                self.assertEqual(worker._playback_state(server.time.monotonic()), (playback, None))
        self.assertEqual([e["sfx_playback_id"] for e in events if e["type"] == "sfx_finished"], list(range(1, 3001)))
        self.assertTrue(engine.running)

    def test_rebind_ipc_command_does_not_emit_stop_or_model_reload(self):
        events = []
        commands = [
            {"cmd": "start", "request_id": 1},
            {"cmd": "rebind_audio", "previous_request_id": 1, "request_id": 2,
             "device": "input", "name": "USB Mic"},
            {"cmd": "stop", "request_id": 3}, {"cmd": "quit"},
        ]
        with (patch.dict(sys.modules, {"sounddevice": self.fake_sd()}),
              patch.object(server, "emit", side_effect=events.append),
              patch.object(server.sys, "stdin", io.StringIO("\n".join(map(json.dumps, commands))))):
            server.main()
        self.assertEqual([e["request_id"] for e in events if e["type"] == "audio_rebound"], [2])
        self.assertEqual([e["request_id"] for e in events if e.get("stopped_ack")], [3])
        self.assertEqual(sum(e["type"] == "state" and e["running"] for e in events), 1)

    def test_input_id_beats_label_and_missing_or_ambiguous_mic_fails_closed(self):
        sd = self.fake_sd()
        find = server._find_device_by_name
        self.assertIsNone(find(sd, "USB Mic 2", "input"))
        self.assertIsNone(find(sd, "USB", "input"))
        self.assertEqual(find(sd, "USB Mic", "input"), 0)
        sd.query_devices().append(dict(sd.query_devices(0)))
        self.assertIsNone(find(sd, "USB Mic", "input"))
        with patch.object(server, "_wasapi_endpoint_id", side_effect=lambda sd, idx: f"id-{idx}"):
            self.assertEqual(find(sd, "old label", "input", "id-3"), 3)
            self.assertIsNone(find(sd, "USB Mic", "input", "id-4"))
        # When PortAudio cannot resolve any WASAPI IDs (missing symbol), fall back to
        # strict unique exact-name match while still refusing duplicates or substrings.
        with patch.object(server, "_wasapi_endpoint_id", return_value=None):
            self.assertIsNone(find(sd, "USB Mic", "input", "id-missing"))
            sd.query_devices().pop()
            self.assertEqual(find(sd, "USB Mic", "input", "id-missing"), 0)
            self.assertIsNone(find(sd, "USB", "input", "id-missing"))

    def test_rebind_output_detaches_mismatched_app_audio_before_activating_new_stream(self):
        sd = self.fake_sd()
        sd.query_devices().append(dict(
            name="Mono Output", hostapi=0, max_input_channels=0,
            max_output_channels=1, default_samplerate=44100,
        ))
        engine = server.RealtimeAudioEngine()
        closed = []

        class StereoAppSource:
            active = True

            def pull_frames(self, num_frames, volume):
                return np.full((num_frames, 2), 0.25 * volume, dtype=np.float32)

            def close(self):
                closed.append(True)

        with patch.dict(sys.modules, {"sounddevice": sd}), patch.object(server, "emit"):
            try:
                engine.start({"request_id": 1})
                engine.soundpad.use_app_audio(StereoAppSource(), "App", playback_id=5)
                callback_errors = []
                original_retire = engine._retire_stream

                def retire_and_fire_new_callback(old_stream):
                    # Simulate the new 1ch PortAudio callback firing while old_stream is closing.
                    mono_out = np.zeros((128, 1), dtype=np.float32)
                    try:
                        engine._out_stream.callback(mono_out, 128, None, None)
                    except Exception as err:
                        callback_errors.append(err)
                    original_retire(old_stream)

                with patch.object(engine, "_retire_stream", side_effect=retire_and_fire_new_callback):
                    engine.rebind_audio({
                        "previous_request_id": 1, "request_id": 2,
                        "device": "output", "name": "Mono Output",
                    })
                self.assertEqual(callback_errors, [])
                self.assertEqual(closed, [True])
                self.assertIsNone(engine.soundpad.current_path)
            finally:
                engine.stop(3)

    def test_render_downmixes_stereo_sfx_into_mono_output_without_broadcast_error(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine.voice_enabled = False

        class StereoSource:
            active = True

            def pull_frames(self, num_frames, volume):
                return np.full((num_frames, 2), 0.4, dtype=np.float32)

            def close(self):
                pass

        engine.soundpad.use_app_audio(StereoSource(), "Stereo", playback_id=1)
        out = np.zeros((64, 1), dtype=np.float32)
        engine._render(out, monitor=False)
        self.assertTrue(np.allclose(out, 0.4, atol=1e-5))

    def test_watchdog_during_warmup_and_reconnect_rejects_old_callbacks(self):
        engine = server.RealtimeAudioEngine()
        emitted = []
        warming, lost = threading.Event(), threading.Event()

        def blocked_warmup(worker):
            warming.set()
            worker.stopped.wait(3)

        def record(event):
            emitted.append(event)
            if event["type"] == "device_lost":
                lost.set()

        with (
            patch.dict(sys.modules, {"sounddevice": self.fake_sd()}),
            patch.object(server, "emit", side_effect=record),
            patch.object(server, "_ensure_ml_imports"),
            patch.object(server.VoiceWorker, "run_model", blocked_warmup),
        ):
            try:
                engine.start({"request_id": 31, "model_path": __file__})
                self.assertTrue(warming.wait(2))
                old = engine._voice_worker
                stale_in, stale_out = engine._in_stream, engine._out_stream
                # A live PortAudio stream can stop delivering callbacks entirely.
                engine._last_callback["input"] -= 10
                self.assertTrue(lost.wait(2))
                self.assertTrue(old.stopped.is_set())
                self.assertFalse(engine.running)
                self.assertEqual([e["request_id"] for e in emitted if e["type"] == "device_lost"], [31])
                self.assertFalse(any(e.get("stopped_ack") for e in emitted))
                engine.start({"request_id": 32})
                self.assertTrue(stale_in.closed and stale_out.closed)
                before = dict(engine._last_callback)
                block = np.ones((64, 2), dtype=np.float32)
                stale_in.callback(block, 64, None, None)
                stale_out.callback(block, 64, None, None)
                self.assertFalse(block.any())
                self.assertEqual(engine._last_callback, before)
                engine.device_lost(old, "output")
                self.assertTrue(engine.running)
                lost.clear()
                engine._out_stream.active = False
                self.assertTrue(lost.wait(2))
                self.assertEqual([e["device"] for e in emitted if e["type"] == "device_lost"],
                                 ["input", "output"])
            finally:
                engine.stop(33)
        self.assertEqual([e["request_id"] for e in emitted if e.get("stopped_ack")], [33])

    def test_short_dropout_recovers_and_optional_monitor_does_not_kill_output(self):
        engine = server.RealtimeAudioEngine()
        worker = server.VoiceWorker(engine, None)
        engine._in_stream, engine._out_stream = _ActiveStream(), _ActiveStream()
        engine._mon_stream = _ActiveStream(False)
        engine._last_callback = {"input": 10., "output": 10.}
        engine._in_stream.active = False
        self.assertIsNone(worker._lost_device(10.))
        self.assertIsNone(worker._lost_device(10.2))
        engine._in_stream.active = True
        self.assertIsNone(worker._lost_device(10.5))
        engine._in_stream.active = False
        self.assertIsNone(worker._lost_device(10.6))
        self.assertEqual(worker._lost_device(11.), "input")
        engine._last_callback = {"monitor": 11.}
        self.assertIsNone(worker._lost_device(11.))
        self.assertEqual(worker._lost_device(11.5), "monitor")

    def test_stopped_load_cleanup_survives_immediate_sfx_start(self):
        engine = server.RealtimeAudioEngine()
        engine.model_path = "cancelled-load.pth"
        events, released = [], threading.Event()
        with (
            patch.dict(sys.modules, {"sounddevice": self.fake_sd()}),
            patch.object(server, "emit", side_effect=events.append),
            patch.object(server, "_release_gpu_memory", side_effect=released.set) as cleanup,
        ):
            try:
                # Simulate the old worker still owning the GPU after stop's short join.
                with server._MODEL_LOCK:
                    engine.stop(41)
                    ticket = engine._cleanup_ticket
                    self.assertIsNotNone(ticket)
                    engine.start({"request_id": 42, "voice_enabled": False})
                    self.assertIs(engine._cleanup_ticket, ticket)
                    self.assertFalse(released.is_set())
                self.assertTrue(released.wait(2))
                with server._MODEL_LOCK:
                    self.assertIsNone(engine._cleanup_ticket)
                self.assertTrue(engine.running)
                cleanup.assert_called_once()
                self.assertEqual([e["request_id"] for e in events if e.get("stopped_ack")], [41])
            finally:
                engine.stop(emit_state=False, release_cache=False)

    def test_superseded_cleanup_cannot_clear_successor_model(self):
        engine = server.RealtimeAudioEngine()
        old = engine._cleanup_ticket = object()
        worker = engine._voice_worker = server.VoiceWorker(engine, {"model_path": "new"})
        engine.running = True
        with (
            patch.object(server, "_release_gpu_memory") as release,
            patch.object(worker, "run_model", side_effect=worker.stopped.set),
            patch.object(worker, "process_inputs"),
        ):
            worker.run()
            self.assertIsNone(engine._cleanup_ticket)
            engine._finish_cleanup(old, True)
            release.assert_not_called()

    def test_stop_sfx_event_has_stream_and_playback_ids(self):
        events = []
        commands = [
            {"cmd": "start", "request_id": 51, "voice_enabled": False},
            {"cmd": "stop_sfx", "sfx_playback_id": 57}, {"cmd": "quit"},
        ]
        with (
            patch.dict(sys.modules, {"sounddevice": self.fake_sd()}),
            patch.object(server, "emit", side_effect=events.append),
            patch.object(server.sys, "stdin", io.StringIO("\n".join(map(json.dumps, commands)))),
        ):
            server.main()
        stopped = [e for e in events if e["type"] == "sfx_stopped"]
        self.assertEqual(stopped, [{"type": "sfx_stopped", "request_id": 51, "sfx_playback_id": 57}])

    def test_application_audio_mixes_in_stereo_without_local_monitor(self):
        class Source:
            active = True
            closed = False

            def pull_frames(self, frames, volume):
                return np.broadcast_to(np.array([0.3, -0.2], dtype=np.float32), (frames, 2)) * volume

            def close(self):
                self.closed = True

        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine.monitor_enabled = True
        engine.soundpad.volume = 1.0
        source = Source()
        engine.soundpad.use_app_audio(source, "Player", 2)
        engine._out_buf.write(np.full(480, 0.1, dtype=np.float32))
        output = np.empty((480, 2), dtype=np.float32)
        engine._on_output(output, len(output), None, None)
        np.testing.assert_allclose(output[:, 0], 0.4)
        np.testing.assert_allclose(output[:, 1], -0.1)
        engine._on_monitor(output, len(output), None, None)
        self.assertFalse(output.any())
        engine.soundpad.stop()
        self.assertTrue(source.closed)

    def test_soundpad_completion_keeps_the_playback_id(self):
        player = server.SoundpadPlayer()
        with TemporaryDirectory() as directory:
            clip = Path(directory) / "clip.wav"
            sf.write(clip, np.ones(480, dtype=np.float32), 48_000)
            player.play(clip, playback_id=4)
            player.pull_frames(480)
            self.assertEqual(player.playback_state(), (4, str(clip)))
            self.assertIsNone(player.pull_frames(480))
            self.assertEqual(player.playback_state(), (4, None))

    def test_soundpad_renders_while_voice_inference_is_busy(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._out_stream = _ActiveStream()
        engine._gate.vad_enabled = False
        engine._block_frame = 7680
        worker = server.VoiceWorker(engine, {})
        engine._voice_worker = worker
        entered = threading.Event()
        release = threading.Event()

        class Converter:
            def prepare_index(self, rate):
                pass

            def process_audio(self, audio, **options):
                entered.set()
                if not release.wait(3):
                    raise TimeoutError("test did not release the converter")
                return audio, 0.2

            def reset(self):
                pass

        clip = np.full(480, 0.2, dtype=np.float32)
        worker.thread = threading.Thread(target=worker.process_inputs, args=(Converter(),))
        with patch.object(engine, "worker_event"):
            worker.thread.start()
            try:
                mic = np.full((7680, 1), 0.2, dtype=np.float32)
                engine._on_input(mic, len(mic), None, None)
                self.assertTrue(entered.wait(3))
                for _ in range(4):
                    engine._on_input(mic, len(mic), None, None)
                self.assertEqual(worker.inputs.qsize(), 2)

                with TemporaryDirectory() as directory:
                    path = Path(directory) / "synthetic.wav"
                    sf.write(path, clip, 48_000, subtype="FLOAT")
                    engine.play_sfx(path)
                out = np.empty((480, 2), dtype=np.float32)
                engine._on_output(out, len(out), None, None)
                np.testing.assert_allclose(out, 0.17)
            finally:
                worker.stopped.set()
                release.set()
                worker.thread.join(timeout=3)
            self.assertFalse(worker.thread.is_alive())

    def test_local_preview_never_mixes_into_virtual_output(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._mon_stream = _ActiveStream()
        engine.soundpad.monitor_enabled = False
        with TemporaryDirectory() as directory:
            path = Path(directory) / "preview.wav"
            sf.write(path, np.full(480, 0.2), 48_000, subtype="FLOAT")
            engine.play_sfx(path, playback_id=3, local_only=True)

            virtual = np.empty((480, 2), dtype=np.float32)
            engine._on_output(virtual, len(virtual), None, None)
            np.testing.assert_array_equal(virtual, 0)
            self.assertTrue(engine.soundpad.is_playing)

            local = np.empty((480, 2), dtype=np.float32)
            engine._on_monitor(local, len(local), None, None)
            np.testing.assert_allclose(local, 0.17)
            engine._on_monitor(local, len(local), None, None)
            self.assertEqual(engine.soundpad.playback_state(), (3, None))

    def test_clip_routing_can_switch_between_all_three_outputs(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._out_stream = _ActiveStream()
        engine._mon_stream = _ActiveStream()
        with TemporaryDirectory() as directory:
            path = Path(directory) / "routes.wav"
            sf.write(path, np.full(480, 0.2), 48_000, subtype="FLOAT")
            for local_only, monitor, expected_mic, expected_speakers in (
                (False, False, 0.17, 0.0),
                (False, True, 0.17, 0.17),
                (True, True, 0.0, 0.17),
            ):
                with self.subTest(local_only=local_only, monitor=monitor):
                    engine.play_sfx(path, local_only=local_only, monitor=monitor)
                    output = np.empty((480, 2), dtype=np.float32)
                    engine._on_output(output, len(output), None, None)
                    np.testing.assert_allclose(output, expected_mic)
                    engine._on_monitor(output, len(output), None, None)
                    np.testing.assert_allclose(output, expected_speakers)

    def test_corrupt_and_empty_wav_fail_fast(self):
        import time

        player = server.SoundpadPlayer()
        with TemporaryDirectory() as directory:
            bad = Path(directory) / "corrupt.wav"
            bad.write_bytes(b"NOT_A_VALID_RIFF_WAV_HEADER_123456")
            t0 = time.perf_counter()
            with self.assertRaises(RuntimeError):
                player.play(str(bad), playback_id=1)
            self.assertLess(time.perf_counter() - t0, 2.0)

            empty = Path(directory) / "empty.wav"
            empty.write_bytes(b"")
            with self.assertRaises(RuntimeError):
                player.play(str(empty), playback_id=2)

    def test_vad_does_not_freeze_remaining_samples_or_double_stack_hangover(self):
        gate = vad_filter.NoiseGateVAD(
            sample_rate=16000,
            threshold_db=-45.0,
            vad_enabled=True,
            hangover_ms=260,
        )
        self.assertIsNotNone(gate._vad)
        self.assertEqual(gate._vad.hangover_samples, 0)

        rng = np.random.default_rng(0)
        t_speech = np.arange(1600, dtype=np.float32) / 16000.0
        voiced = (0.15 * np.sin(2.0 * np.pi * 220.0 * t_speech)).astype(np.float32)
        quiet_floor = np.full(1600, 0.002, dtype=np.float32)  # ~ -54 dBFS (< -45 dB)
        non_speech = rng.normal(0.0, 0.015, 1600).astype(np.float32)  # ~ -36 dBFS (> -45 dB)

        # Isolate VADProcessor + NoiseGateVAD hangover logic by disabling webrtcvad's C-level
        # GMM hysteresis while still running real VADProcessor.is_speech & _is_sustained_voice.
        with patch.object(gate._vad.vad, "is_speech", return_value=False):
            # 1. Voiced 220 Hz periodic speech passes real _is_sustained_voice and arms NoiseGateVAD.
            allowed, _ = gate.check(voiced)
            self.assertTrue(allowed)
            self.assertEqual(gate._vad.remaining_samples, 0)

            # 2. Regression for frozen VADProcessor.remaining_samples: even if remaining_samples
            # were non-zero, below-gate silence clears it and keeps adapting noise_rms smoothly.
            gate._vad.remaining_samples = 4160
            gate._vad.noise_rms = 0.0001
            for _ in range(4):
                gate.check(quiet_floor)
            self.assertEqual(gate._vad.remaining_samples, 0)
            self.assertEqual(gate._remaining, 0)
            self.assertGreater(gate._vad.noise_rms, 0.0001)

            # 3. A later non-speech transient above threshold must NOT pass via stale VAD hangover.
            allowed_non_speech, rms_db = gate.check(non_speech)
            self.assertGreater(rms_db, gate.threshold_db)
            self.assertFalse(allowed_non_speech)

            # 4. Verify hangover does NOT double-stack (260 ms = 4160 samples -> 3 x 100 ms chunks,
            # 4th chunk at 300-400 ms must be gated off instead of extending to 520+ ms).
            allowed, _ = gate.check(voiced)
            self.assertTrue(allowed)
            post_speech = [
                gate.check(rng.normal(0.0, 0.015, 1600).astype(np.float32))[0] for _ in range(5)
            ]
            self.assertEqual(post_speech, [True, True, True, False, False])

    def test_soundpad_speakers_and_mic_stays_active_until_both_tracks_finish(self):
        player = soundpad.SoundpadPlayer()
        with TemporaryDirectory() as directory:
            clip = Path(directory) / "dual.wav"
            sf.write(clip, np.full(480, 0.25, dtype=np.float32), 48_000, subtype="FLOAT")

            # Virtual mic finishes first, monitor finishes second.
            player.play(str(clip), output_sr=48_000, monitor_sr=48_000, playback_id=7, local_only=False)
            self.assertIsNotNone(player.pull_frames(480, monitor=False))
            self.assertIsNone(player.pull_frames(480, monitor=False))
            self.assertEqual(player.playback_state(), (7, str(clip)))
            self.assertIsNotNone(player.pull_frames(480, monitor=True))
            self.assertIsNone(player.pull_frames(480, monitor=True))
            self.assertEqual(player.playback_state(), (7, None))

            # Monitor finishes first, virtual mic finishes second.
            player.play(str(clip), output_sr=48_000, monitor_sr=48_000, playback_id=8, local_only=False)
            self.assertIsNotNone(player.pull_frames(480, monitor=True))
            self.assertIsNone(player.pull_frames(480, monitor=True))
            self.assertEqual(player.playback_state(), (8, str(clip)))
            self.assertIsNotNone(player.pull_frames(480, monitor=False))
            self.assertIsNone(player.pull_frames(480, monitor=False))
            self.assertEqual(player.playback_state(), (8, None))

    def test_soundpad_play_after_app_audio_closes_previous_source_and_caches_resample(self):
        class Source:
            def __init__(self):
                self.active = True
                self.closed = False

            def pull_frames(self, frames, volume):
                return np.full((frames, 2), 0.1 * volume, dtype=np.float32)

            def close(self):
                self.closed = True

        player = soundpad.SoundpadPlayer()
        src1 = Source()
        player.use_app_audio(src1, "App1", 10)
        with TemporaryDirectory() as directory:
            clip = Path(directory) / "sfx.wav"
            sf.write(clip, np.full(960, 0.4, dtype=np.float32), 48_000, subtype="FLOAT")

            # Calling play() without stop() must close src1 and clear _app_source.
            with patch.object(soundpad, "_resample", wraps=soundpad._resample) as spy_resample:
                player.play(str(clip), output_sr=44_100, monitor_sr=44_100, playback_id=11)
                self.assertTrue(src1.closed)
                self.assertIsNone(player._app_source)
                rate_changes = [
                    (call.args[1], call.args[2])
                    for call in spy_resample.call_args_list
                    if call.args[1] != call.args[2]
                ]
                self.assertEqual(rate_changes, [(48_000, 44_100)])
                first_calls = spy_resample.call_count

                # Replaying the same clip at 44.1 kHz hits the resampled cache without re-resampling.
                player.play(str(clip), output_sr=44_100, monitor_sr=44_100, playback_id=12)
                self.assertEqual(spy_resample.call_count, first_calls)

            # Calling use_app_audio() without stop() clears previous clip tracks and closes prior source.
            src2 = Source()
            player.use_app_audio(src2, "App2", 13)
            self.assertEqual(player._tracks, [None, None])
            self.assertEqual(player._cursors, [0, 0])
            self.assertFalse(player._local_only)

            src3 = Source()
            player.use_app_audio(src3, "App3", 14)
            self.assertTrue(src2.closed)
            self.assertFalse(src3.closed)
            player.stop()
            self.assertTrue(src3.closed)

    def test_voice_worker_stops_writing_silence_after_tail_drains(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._out_stream = _ActiveStream()
        engine._block_frame = 4800
        engine._gate = vad_filter.NoiseGateVAD(
            sample_rate=16000, threshold_db=-45.0, vad_enabled=False, hangover_ms=0
        )
        engine._out_buf = server.AudioRingBuffer(max_samples=48000, preroll_samples=0)
        worker = server.VoiceWorker(engine, {})
        engine._voice_worker = worker

        audio_done = threading.Event()
        silence_count = 0
        silence_events = [threading.Event() for _ in range(4)]

        class Converter:
            def __init__(self):
                self._tail_remaining = 0

            def prepare_index(self, rate):
                pass

            def process_audio(self, audio, **options):
                self._tail_remaining = 480
                audio_done.set()
                return audio.copy(), 0.2

            def process_silence(self, block_size):
                nonlocal silence_count
                out = np.zeros(block_size, dtype=np.float32)
                if self._tail_remaining > 0:
                    out[: self._tail_remaining] = 0.05
                    self._tail_remaining = 0
                idx = silence_count
                silence_count += 1
                if idx < len(silence_events):
                    silence_events[idx].set()
                return out

            def reset(self):
                self._tail_remaining = 0

        vc = Converter()
        worker.thread = threading.Thread(target=worker.process_inputs, args=(vc,))
        with patch.object(engine, "worker_event"):
            worker.thread.start()
            try:
                loud = np.full((4800, 1), 0.2, dtype=np.float32)
                silent = np.zeros((4800, 1), dtype=np.float32)

                # 1. Active speech writes to output buffer.
                worker.submit(loud, False)
                self.assertTrue(audio_done.wait(3))
                # Wait briefly for output write to complete.
                out = np.empty((4800, 1), dtype=np.float32)
                for _ in range(50):
                    if engine._out_buf.has_audio():
                        break
                    threading.Event().wait(0.01)
                self.assertTrue(engine._out_buf.has_audio())
                engine._out_buf.read_into(out)
                self.assertFalse(engine._out_buf.has_audio())

                # 2. First silence block drains tail and writes it to output buffer.
                worker.submit(silent, False)
                self.assertTrue(silence_events[0].wait(3))
                for _ in range(50):
                    if engine._out_buf.has_audio():
                        break
                    threading.Event().wait(0.01)
                self.assertTrue(engine._out_buf.has_audio())
                engine._out_buf.read_into(out)
                np.testing.assert_allclose(out[:480, 0], 0.05)
                self.assertFalse(engine._out_buf.has_audio())

                # 3. Subsequent pure silence blocks must NOT write zeros into output buffer.
                for i in range(1, 4):
                    worker.submit(silent, False)
                    self.assertTrue(silence_events[i].wait(3))
                # Give worker a moment to finish loop iteration.
                threading.Event().wait(0.05)
                self.assertFalse(engine._out_buf.has_audio())
            finally:
                worker.stopped.set()
                worker.thread.join(timeout=3)
            self.assertFalse(worker.thread.is_alive())

    def test_stream_resampler_continuous_across_chunk_boundaries_44100_to_48000(self):
        src_sr = 44_100
        dst_sr = 48_000
        freq = 440.0
        n_total = src_sr  # 1 second
        t = np.arange(n_total, dtype=np.float64) / src_sr
        signal = np.sin(2.0 * np.pi * freq * t).astype(np.float32)

        resampler = server._StreamResampler(src_sr, dst_sr)
        chunk_size = 4096
        pieces = []
        boundaries = []
        cursor = 0
        for start in range(0, n_total, chunk_size):
            piece = resampler.process(signal[start : start + chunk_size])
            if cursor > 0 and piece.size > 0:
                boundaries.append(cursor)
            pieces.append(piece)
            cursor += piece.size

        streamed = np.concatenate(pieces)
        self.assertEqual(streamed.dtype, np.float32)
        self.assertTrue(np.isfinite(streamed).all())
        self.assertGreater(streamed.size, dst_sr - 512)

        # Ideal maximum first difference for unit-amplitude 440 Hz sine at 48 kHz is ~0.0576.
        # A click/discontinuity at chunk boundaries would spike the second difference far above ~0.004.
        second_diff = np.abs(np.diff(streamed, n=2))
        interior_max = float(np.max(second_diff[256:-256]))
        self.assertLess(interior_max, 0.01)
        for idx in boundaries:
            if 256 <= idx < streamed.size - 256:
                window_max = float(np.max(second_diff[idx - 4 : idx + 4]))
                self.assertLess(window_max, 0.01, f"Discontinuity detected at boundary {idx}")

        # Resetting clears filter state so processing the first chunk again is identical.
        resampler.reset()
        replayed = resampler.process(signal[:chunk_size])
        np.testing.assert_allclose(replayed, pieces[0], atol=1e-6)

    def test_device_start_failure_emits_error_not_model_failed(self):
        emitted = []
        fake_stdin = io.StringIO(
            json.dumps({"cmd": "start", "request_id": 42, "model_path": "fake.pth"}) + "\n"
            + json.dumps({"cmd": "quit"}) + "\n"
        )

        def failing_start(self, cfg):
            self._request_id = cfg.get("request_id")
            raise RuntimeError("未找到可用的物理麦克风输入设备。")

        with (
            patch.object(server, "emit", side_effect=emitted.append),
            patch.object(server.RealtimeAudioEngine, "start", failing_start),
            patch.object(server.sys, "stdin", fake_stdin),
        ):
            server.main()

        errors = [e for e in emitted if e.get("type") == "error"]
        failed_progress = [
            e for e in emitted if e.get("type") == "model_progress" and e.get("stage") == "failed"
        ]
        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0]["request_id"], 42)
        self.assertIn("未找到可用的物理麦克风输入设备", errors[0]["message"])
        self.assertEqual(failed_progress, [])

    def test_real_webrtcvad_advances_during_silence_and_rejects_low_60hz_hum(self):
        gate = vad_filter.NoiseGateVAD(
            sample_rate=16000,
            threshold_db=-75.0,
            vad_enabled=True,
            hangover_ms=260,
        )
        self.assertEqual(gate.backend_name, "webrtcvad+periodicity")
        self.assertIsNotNone(gate._vad)

        chunk_len = 4480  # 0.28s at 16 kHz (balanced block size)
        t = np.arange(chunk_len, dtype=np.float32) / 16000.0
        voiced = (
            0.12 * np.sin(2.0 * np.pi * 220.0 * t)
            + 0.06 * np.sin(2.0 * np.pi * 440.0 * t)
            + 0.03 * np.sin(2.0 * np.pi * 660.0 * t)
        ).astype(np.float32)
        silence = np.zeros(chunk_len, dtype=np.float32)
        hum_rms = 10.0 ** (-65.0 / 20.0)
        hum_60hz = (hum_rms * np.sqrt(2.0) * np.sin(2.0 * np.pi * 60.0 * t)).astype(np.float32)

        allowed_speech, _ = gate.check(voiced)
        self.assertTrue(allowed_speech)

        # Feed 2.24s (8 x 0.28s) of below-threshold silence through real WebRTC VAD.
        for _ in range(8):
            gate.check(silence)
        self.assertEqual(gate._remaining, 0)
        self.assertEqual(gate._vad.remaining_samples, 0)

        # A -65 dBFS 60 Hz hum is above the -75 dBFS gate but must be rejected by real VAD.
        allowed_hum, hum_db = gate.check(hum_60hz)
        self.assertGreater(hum_db, -75.0)
        self.assertAlmostEqual(hum_db, -65.0, delta=1.0)
        self.assertFalse(allowed_hum)

    def test_44100_input_decoupled_20ms_capture_triggers_within_one_block_and_after_overflow(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._out_stream = _ActiveStream()
        engine._input_sr = 44_100
        engine._output_sr = 48_000
        engine._block_frame = 13440  # 0.28s at 48 kHz
        in_block = max(256, round(44_100 * 0.02))  # 882 samples (~20 ms)
        engine._input_block = in_block
        engine._gate = vad_filter.NoiseGateVAD(
            sample_rate=16000, threshold_db=-45.0, vad_enabled=False, hangover_ms=0
        )
        engine._out_buf = server.AudioRingBuffer(max_samples=48000, preroll_samples=0)

        worker = server.VoiceWorker(engine, {})
        block_sec = engine._block_frame / float(server.TARGET_SR)
        cb_sec = in_block / float(engine._input_sr)
        expected_qsize = max(2, math.ceil(block_sec / cb_sec) * 2)
        self.assertEqual(worker.inputs.maxsize, expected_qsize)
        self.assertGreater(worker.inputs.maxsize, 2)

        inferred_at = []
        first_done = threading.Event()
        second_done = threading.Event()
        reset_count = 0
        submitted_chunks = 0

        class Converter:
            def prepare_index(self, rate):
                pass

            def process_audio(self, audio, **options):
                inferred_at.append(submitted_chunks)
                if len(inferred_at) == 1:
                    first_done.set()
                elif len(inferred_at) == 2:
                    second_done.set()
                return audio.copy(), 0.2

            def process_silence(self, block_size):
                return np.zeros(block_size, dtype=np.float32)

            def reset(self):
                nonlocal reset_count
                reset_count += 1

        worker.thread = threading.Thread(target=worker.process_inputs, args=(Converter(),))
        chunk = np.full((in_block, 1), 0.2, dtype=np.float32)
        with patch.object(engine, "worker_event"):
            worker.thread.start()
            try:
                # 1. Cold start: feed 20 ms chunks until first inference fires.
                for _ in range(30):
                    submitted_chunks += 1
                    worker.submit(chunk, False)
                    if first_done.wait(0.05):
                        break
                self.assertTrue(first_done.is_set())
                cold_sec = inferred_at[0] * cb_sec
                self.assertLessEqual(cold_sec, block_sec + 0.025)

                # 2. Overflow reset: trigger overflow, then measure audio needed for next inference.
                overflow_start = submitted_chunks
                submitted_chunks += 1
                worker.submit(chunk, True)
                for _ in range(30):
                    if second_done.wait(0.05):
                        break
                    submitted_chunks += 1
                    worker.submit(chunk, False)
                self.assertTrue(second_done.is_set())
                self.assertGreaterEqual(reset_count, 1)
                post_overflow_sec = (inferred_at[1] - overflow_start) * cb_sec
                self.assertLessEqual(post_overflow_sec, block_sec + 0.025)
            finally:
                worker.stopped.set()
                worker.thread.join(timeout=3)
            self.assertFalse(worker.thread.is_alive())

    def test_stream_resampler_flush_drains_tail_on_silence_and_recovers_after_error(self):
        # 1. Unit-level flush and recovery after runtime stream error.
        resampler = server._StreamResampler(48_000, 44_100)
        self.assertIsNotNone(resampler._stream)
        t = np.arange(4800, dtype=np.float32) / 48_000.0
        tone = (0.3 * np.sin(2.0 * np.pi * 440.0 * t)).astype(np.float32)
        head = resampler.process(tone)
        self.assertLess(head.size, 4410)
        tail = resampler.flush()
        self.assertGreater(tail.size, 0)
        self.assertEqual(head.size + tail.size, 4410)

        class BrokenStream:
            def resample_chunk(self, arr, last=False):
                raise RuntimeError("transient soxr failure")

        resampler._stream = BrokenStream()
        fallback_out = resampler.process(tone)
        self.assertEqual(fallback_out.size, 4410)
        self.assertIsNone(resampler._stream)
        resampler.reset()
        self.assertIsNotNone(resampler._stream)
        recovered = resampler.process(tone)
        np.testing.assert_allclose(recovered, head, atol=1e-6)

        # 2. Worker-level flush on normal transition to silence (48 kHz -> 44.1 kHz).
        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine.monitor_enabled = True
        engine._out_stream = _ActiveStream()
        engine._mon_stream = _ActiveStream()
        engine._block_frame = 4800
        engine._input_block = 4800
        engine._output_sr = 44_100
        engine._mon_sr = 44_100
        engine._gate = vad_filter.NoiseGateVAD(
            sample_rate=16000, threshold_db=-45.0, vad_enabled=False, hangover_ms=0
        )
        engine._out_buf = server.AudioRingBuffer(max_samples=44100, preroll_samples=0)
        engine._mon_buf = server.AudioRingBuffer(max_samples=44100, preroll_samples=0)
        worker = server.VoiceWorker(engine, {})

        speech_done = threading.Event()
        silence_done = [threading.Event(), threading.Event()]
        silence_calls = 0

        class Converter:
            def __init__(self):
                self._tail_remaining = 0

            def prepare_index(self, rate):
                pass

            def process_audio(self, audio, **options):
                speech_done.set()
                return audio.copy(), 0.2

            def process_silence(self, block_size):
                nonlocal silence_calls
                idx = silence_calls
                silence_calls += 1
                if idx < len(silence_done):
                    silence_done[idx].set()
                return np.zeros(block_size, dtype=np.float32)

            def reset(self):
                pass

        worker.thread = threading.Thread(target=worker.process_inputs, args=(Converter(),))
        with patch.object(engine, "worker_event"):
            worker.thread.start()
            try:
                worker.submit(tone[:, None], False)
                self.assertTrue(speech_done.wait(3))
                for _ in range(50):
                    if engine._out_buf._size > 0 and engine._mon_buf._size > 0:
                        break
                    threading.Event().wait(0.01)
                head_out_n = engine._out_buf._size
                head_mon_n = engine._mon_buf._size
                self.assertGreater(head_out_n, 0)
                self.assertLess(head_out_n, 4410)
                self.assertEqual(head_out_n, head_mon_n)
                engine._out_buf.clear()
                engine._mon_buf.clear()

                # First pure-silence block must flush the buffered 48->44.1 kHz tail.
                silent = np.zeros((4800, 1), dtype=np.float32)
                worker.submit(silent, False)
                self.assertTrue(silence_done[0].wait(3))
                for _ in range(50):
                    if engine._out_buf._size > 0 and engine._mon_buf._size > 0:
                        break
                    threading.Event().wait(0.01)
                tail_out_n = engine._out_buf._size
                tail_mon_n = engine._mon_buf._size
                self.assertGreater(tail_out_n, 0)
                self.assertEqual(head_out_n + tail_out_n, 4410)
                self.assertEqual(head_mon_n + tail_mon_n, 4410)
                engine._out_buf.clear()
                engine._mon_buf.clear()

                # Subsequent pure-silence block must not write anything further.
                worker.submit(silent, False)
                self.assertTrue(silence_done[1].wait(3))
                threading.Event().wait(0.05)
                self.assertFalse(engine._out_buf.has_audio())
                self.assertFalse(engine._mon_buf.has_audio())
            finally:
                worker.stopped.set()
                worker.thread.join(timeout=3)
            self.assertFalse(worker.thread.is_alive())

    def test_dead_monitor_and_output_streams_finish_soundpad_tracks_with_playback_id_guard(self):
        engine = server.RealtimeAudioEngine()
        engine.running = True
        out_stream = _ActiveStream(active=True)
        mon_stream = _ActiveStream(active=True)
        engine._out_stream = out_stream
        engine._mon_stream = mon_stream
        worker = server.VoiceWorker(engine, None)
        engine._voice_worker = worker

        events = []
        with patch.object(server, "emit", side_effect=events.append):
            with TemporaryDirectory() as directory:
                clip = Path(directory) / "dual.wav"
                sf.write(clip, np.full(480, 0.25, dtype=np.float32), 48_000, subtype="FLOAT")

                # 1. Stale playback_id guard must not clear a newly started clip.
                engine.play_sfx(str(clip), playback_id=10, local_only=False, monitor=True)
                engine.soundpad.finish_track(monitor=True, playback_id=9)
                self.assertIsNotNone(engine.soundpad._tracks[1])
                self.assertEqual(engine.soundpad.playback_state(), (10, str(clip)))

                # 2. Drain output track, then kill monitor stream -> SpeakersAndMic completes.
                self.assertIsNotNone(engine.soundpad.pull_frames(480, monitor=False))
                self.assertIsNone(engine.soundpad.pull_frames(480, monitor=False))
                self.assertEqual(engine.soundpad.playback_state(), (10, str(clip)))

                mon_stream.active = False
                worker.last_metrics = 0.0
                worker.emit_metrics(-90.0, True, 0.0)
                self.assertIsNone(engine.soundpad._tracks[1])
                self.assertEqual(engine.soundpad.playback_state(), (10, None))
                self.assertFalse(events[-1]["sfx_playing"])
                self.assertIsNone(events[-1]["sfx_path"])
                self.assertEqual(events[-1]["sfx_playback_id"], 10)

            # 3. Dead output stream closes active app audio source and stops reporting active.
            class AppSource:
                def __init__(self):
                    self.active = True
                    self.closed = False

                def pull_frames(self, frames, volume):
                    return np.zeros((frames, 2), dtype=np.float32)

                def close(self):
                    self.closed = True
                    self.active = False

            mon_stream.active = True
            source = AppSource()
            engine.soundpad.use_app_audio(source, "MusicApp", 11)
            self.assertEqual(engine.soundpad.playback_state(), (11, "MusicApp"))

            out_stream.active = False
            worker.last_metrics = 0.0
            worker.emit_metrics(-90.0, True, 0.0)
            self.assertTrue(source.closed)
            self.assertIsNone(engine.soundpad._app_source)
            self.assertEqual(engine.soundpad.playback_state(), (11, None))
            self.assertFalse(events[-1]["sfx_playing"])
            self.assertEqual(events[-1]["sfx_playback_id"], 11)

    def test_stopped_ack_and_internal_start_stop_suppression(self):
        # 1. Internal stop(emit_state=False) inside start() emits no running=False state event.
        created_input_blocks = []

        class FakeStream(_ActiveStream):
            def __init__(self, **kwargs):
                super().__init__(active=True)
                self.kwargs = kwargs
                if "blocksize" in kwargs and kwargs.get("callback") is not None:
                    created_input_blocks.append(kwargs["blocksize"])

        fake_sd = types.SimpleNamespace(
            _terminate=lambda: None,
            _initialize=lambda: None,
            query_hostapis=lambda: [{"name": "Windows WASAPI"}],
            query_devices=lambda idx=None: (
                [
                    {
                        "name": "USB Mic",
                        "hostapi": 0,
                        "max_input_channels": 1,
                        "max_output_channels": 0,
                        "default_samplerate": 44100.0,
                    },
                    {
                        "name": "CABLE Input (VB-Audio Virtual Cable)",
                        "hostapi": 0,
                        "max_input_channels": 0,
                        "max_output_channels": 2,
                        "default_samplerate": 48000.0,
                    },
                    {
                        "name": "Speakers",
                        "hostapi": 0,
                        "max_input_channels": 0,
                        "max_output_channels": 2,
                        "default_samplerate": 48000.0,
                    },
                ]
                if idx is None
                else [
                    {
                        "name": "USB Mic",
                        "hostapi": 0,
                        "max_input_channels": 1,
                        "max_output_channels": 0,
                        "default_samplerate": 44100.0,
                    },
                    {
                        "name": "CABLE Input (VB-Audio Virtual Cable)",
                        "hostapi": 0,
                        "max_input_channels": 0,
                        "max_output_channels": 2,
                        "default_samplerate": 48000.0,
                    },
                    {
                        "name": "Speakers",
                        "hostapi": 0,
                        "max_input_channels": 0,
                        "max_output_channels": 2,
                        "default_samplerate": 48000.0,
                    },
                ][idx]
            ),
            InputStream=lambda **kwargs: FakeStream(**kwargs),
            OutputStream=lambda **kwargs: FakeStream(**kwargs),
        )

        emitted = []
        engine = server.RealtimeAudioEngine()
        with (
            patch.dict(sys.modules, {"sounddevice": fake_sd}),
            patch.object(server, "emit", side_effect=emitted.append),
        ):
            engine.start({"request_id": 3, "voice_enabled": True, "virtual_output": True})
            try:
                stopped_states = [
                    e for e in emitted if e.get("type") == "state" and e.get("running") is False
                ]
                running_states = [
                    e for e in emitted if e.get("type") == "state" and e.get("running") is True
                ]
                self.assertEqual(stopped_states, [])
                self.assertEqual(len(running_states), 1)
                self.assertEqual(running_states[0]["request_id"], 3)
                # Also verify 44.1 kHz input used ~20 ms decoupled blocksize.
                self.assertEqual(engine._input_block, round(44100 * 0.02))
                self.assertEqual(created_input_blocks[0], round(44100 * 0.02))

                # 2. Explicit stop(request_id=7) emits stopped_ack=True with request_id=7.
                emitted.clear()
                engine.stop(request_id=7)
                stopped_states = [
                    e for e in emitted if e.get("type") == "state" and e.get("running") is False
                ]
                self.assertEqual(len(stopped_states), 1)
                self.assertIs(stopped_states[0]["stopped_ack"], True)
                self.assertEqual(stopped_states[0]["request_id"], 7)
            finally:
                engine.stop(emit_state=False)

        # 3. start() failure via main() emits stopped_ack=False, and cmd=="stop" emits stopped_ack=True.
        ipc_emitted = []
        fake_stdin = io.StringIO(
            json.dumps({"cmd": "start", "request_id": 5}) + "\n"
            + json.dumps({"cmd": "stop", "request_id": 7}) + "\n"
            + json.dumps({"cmd": "quit"}) + "\n"
        )

        def failing_start(self, cfg):
            self.stop(emit_state=False)
            self._request_id = cfg.get("request_id")
            raise RuntimeError("device open failed")

        with (
            patch.object(server, "emit", side_effect=ipc_emitted.append),
            patch.object(server.RealtimeAudioEngine, "start", failing_start),
            patch.object(server.sys, "stdin", fake_stdin),
        ):
            server.main()

        stopped_states = [
            e for e in ipc_emitted if e.get("type") == "state" and e.get("running") is False
        ]
        # Expect: [0] from start() failure (stopped_ack=False, request_id=5),
        # [1] from explicit stop (stopped_ack=True, request_id=7),
        # [2] from quit cleanup (stopped_ack=False).
        self.assertGreaterEqual(len(stopped_states), 2)
        self.assertIs(stopped_states[0]["stopped_ack"], False)
        self.assertEqual(stopped_states[0]["request_id"], 5)
        self.assertIs(stopped_states[1]["stopped_ack"], True)
        self.assertEqual(stopped_states[1]["request_id"], 7)

    def test_emit_metrics_handles_stream_active_exception_without_crashing(self):
        class BrokenActiveStream:
            @property
            def active(self):
                raise RuntimeError("PortAudioError: device disconnected")

        engine = server.RealtimeAudioEngine()
        engine.running = True
        engine._out_stream = _ActiveStream()
        engine._mon_stream = BrokenActiveStream()
        worker = server.VoiceWorker(engine, None)
        engine._voice_worker = worker

        events = []
        with TemporaryDirectory() as directory:
            path = Path(directory) / "clip.wav"
            sf.write(path, np.full(480, 0.2, dtype=np.float32), 48_000, subtype="FLOAT")
            engine.play_sfx(path, playback_id=19, local_only=False, monitor=True)
            # Drain output track; monitor track cannot drain because mon_stream.active raises.
            out = np.empty((480, 2), dtype=np.float32)
            engine._on_output(out, len(out), None, None)
            engine._on_output(out, len(out), None, None)
            self.assertEqual(engine.soundpad.playback_state(), (19, str(path)))

            with patch.object(engine, "worker_event", side_effect=lambda _w, e: events.append(e)):
                worker.last_metrics = 0.0
                worker.emit_metrics(-90.0, True, 0.0)

        self.assertEqual(engine.soundpad.playback_state(), (19, None))
        self.assertEqual([e["type"] for e in events], ["sfx_finished", "metrics"])
        self.assertEqual(events[0]["sfx_playback_id"], 19)
        self.assertFalse(events[1]["sfx_playing"])
        self.assertIsNone(events[1]["sfx_path"])

    def test_stream_resampler_fallback_sets_discontinuity_flag(self):
        resampler = server._StreamResampler(44_100, 48_000)

        class BrokenStream:
            def resample_chunk(self, arr, last=False):
                raise RuntimeError("soxr runtime failure")

        resampler._stream = BrokenStream()
        self.assertFalse(resampler.consume_discontinuity())
        out = resampler.process(np.ones(882, dtype=np.float32))
        self.assertEqual(out.size, 960)
        self.assertTrue(resampler.consume_discontinuity())
        self.assertFalse(resampler.consume_discontinuity())

    def test_decimator_3x_exact_length_continuity_and_stopband(self):
        dec_stream = server._Decimator3x()
        dec_single = server._Decimator3x()

        t = np.arange(13440 * 3, dtype=np.float64) / 48_000.0
        # Passband speech-band sum (440 Hz + 2200 Hz) + out-of-band alias tone (12 kHz).
        sig = (
            0.35 * np.sin(2.0 * np.pi * 440.0 * t)
            + 0.20 * np.sin(2.0 * np.pi * 2200.0 * t)
            + 0.30 * np.sin(2.0 * np.pi * 12000.0 * t)
        ).astype(np.float32)

        chunks = [dec_stream.process(sig[i : i + 13440]) for i in range(0, sig.size, 13440)]
        self.assertEqual([c.size for c in chunks], [4480, 4480, 4480])
        streamed = np.concatenate(chunks)
        single = dec_single.process(sig)
        # Streaming across 280ms chunks must match single-shot filtering to float32 precision.
        self.assertLess(float(np.max(np.abs(streamed - single))), 1e-6)

        # Out-of-band 12 kHz tone must be strongly attenuated (>90 dB) in 16 kHz output.
        dec_alias = server._Decimator3x()
        alias_in = (0.5 * np.sin(2.0 * np.pi * 12000.0 * t[:13440])).astype(np.float32)
        alias_out = dec_alias.process(alias_in)[64:]
        self.assertLess(float(np.sqrt(np.mean(alias_out**2))), 1e-5)

        # reset() clears filter history cleanly.
        dec_stream.reset()
        zeros_out = dec_stream.process(np.zeros(480, dtype=np.float32))
        self.assertEqual(zeros_out.size, 160)
        self.assertEqual(float(np.max(np.abs(zeros_out))), 0.0)


if __name__ == "__main__":
    unittest.main()
