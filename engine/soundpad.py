"""Thread-safe local audio playback track for Soundpad (bypasses RVC voice conversion)."""

import os
import threading
from collections import OrderedDict
import numpy as np


TARGET_SR = 48000


def _resample(audio, src, dst):
    if src == dst or not audio.size:
        return audio
    try:
        import soxr

        return soxr.resample(audio, src, dst, quality="HQ")
    except (ImportError, ValueError):
        length = round(audio.size * dst / src)
        positions = np.arange(length, dtype=np.float64) * (src / dst)
        return np.interp(positions, np.arange(audio.size), audio).astype(np.float32)


_SOUNDFILE_NATIVE_EXTS = {".wav", ".wave", ".flac", ".ogg", ".oga", ".aif", ".aiff"}


def _decode_audio_48k_mono(file_path: str) -> np.ndarray:
    """Decode WAV/FLAC/OGG/MP3/M4A into 48 kHz mono float32 numpy array."""
    if not os.path.isfile(file_path):
        raise FileNotFoundError(f"Audio file not found: {file_path}")
    if os.path.getsize(file_path) == 0:
        raise RuntimeError(f"音频文件为空或已损坏: {os.path.basename(file_path)}")

    ext = os.path.splitext(file_path)[1].lower()
    audio = None
    sr = None
    sf_err = None

    # Fast path via soundfile (WAV, FLAC, OGG, MP3 on newer libsndfile)
    try:
        import soundfile as sf

        data, sr = sf.read(file_path, dtype="float32", always_2d=True)
        audio = data.mean(axis=1)
    except Exception as err:
        sf_err = err
        audio = None

    # For WAV/FLAC/OGG that libsndfile natively supports, fail fast on corrupt headers/data
    # instead of spending 20-30s cold-importing librosa/numba only to fail again.
    if audio is None and ext in _SOUNDFILE_NATIVE_EXTS:
        raise RuntimeError(
            f"无法解码音频文件 '{os.path.basename(file_path)}'（文件可能已损坏）: {sf_err}"
        ) from sf_err

    # Fallback via PyAV (lightweight) for M4A / AAC / legacy MP3
    if audio is None:
        try:
            import av

            chunks = []
            with av.open(file_path) as container:
                stream = next((s for s in container.streams if s.type == "audio"), None)
                if stream is None:
                    raise RuntimeError("No audio stream found")
                sr = int(stream.rate or TARGET_SR)
                resampler = av.audio.resampler.AudioResampler(
                    format="fltp", layout="mono", rate=TARGET_SR
                )
                for frame in container.decode(stream):
                    for resampled in resampler.resample(frame):
                        chunks.append(resampled.to_ndarray()[0])
            if not chunks:
                raise RuntimeError("Decoded empty audio stream")
            audio = np.concatenate(chunks).astype(np.float32, copy=False)
            sr = TARGET_SR
        except Exception as err:
            raise RuntimeError(
                f"无法解码音频文件 '{os.path.basename(file_path)}'（建议转换为 WAV/MP3/FLAC/OGG）: {err}"
            ) from err

    if audio is None or audio.size == 0:
        raise RuntimeError(f"音频文件不包含有效采样数据: {os.path.basename(file_path)}")

    audio = np.asarray(_resample(audio, sr, TARGET_SR), dtype=np.float32)
    peak = float(np.max(np.abs(audio))) if audio.size > 0 else 0.0
    if peak > 1.0:
        audio = audio / peak
    return audio


class SoundpadPlayer:
    """Plays decoded audio directly into the virtual mic mixer without RVC processing."""

    def __init__(self):
        self._lock = threading.Lock()
        self._cache = OrderedDict()
        self._cache_bytes = 0
        self._tracks = [None, None]
        self._track_srs = [TARGET_SR, TARGET_SR]
        self._cursors = [0, 0]
        self._current_path: str | None = None
        self._playback_id = None
        self._app_source = None
        self._local_only = False
        self._clip_gain: float = 1.0
        self._fade_samples: list[int] = [0, 0]
        self._fade_total: list[int] = [0, 0]
        self.volume: float = 0.85
        self.monitor_enabled: bool = True

    def _cache_put(self, cache_key, arr: np.ndarray) -> None:
        budget = 32 * 1024**2
        if arr.nbytes > budget:
            return
        if cache_key in self._cache:
            old = self._cache.pop(cache_key)
            self._cache_bytes -= old.nbytes
        while self._cache and (
            self._cache_bytes + arr.nbytes > budget or len(self._cache) >= 32
        ):
            _, evicted = self._cache.popitem(last=False)
            self._cache_bytes -= evicted.nbytes
        self._cache[cache_key] = arr
        self._cache_bytes += arr.nbytes

    def _get_track(self, file_key, norm_path: str, dst_sr: int, base_audio=None):
        dst_sr = int(dst_sr)
        cache_key = (file_key, dst_sr)
        cached = self._cache.get(cache_key)
        if cached is not None:
            self._cache.move_to_end(cache_key)
            return cached, base_audio
        if base_audio is None:
            base_key = (file_key, TARGET_SR)
            base_audio = self._cache.get(base_key)
            if base_audio is not None:
                self._cache.move_to_end(base_key)
            else:
                base_audio = _decode_audio_48k_mono(norm_path)
                self._cache_put(base_key, base_audio)
        if dst_sr == TARGET_SR:
            return base_audio, base_audio
        resampled = np.asarray(_resample(base_audio, TARGET_SR, dst_sr), dtype=np.float32)
        self._cache_put(cache_key, resampled)
        return resampled, base_audio

    def play(
        self,
        file_path: str,
        output_sr=TARGET_SR,
        monitor_sr=None,
        playback_id=None,
        *,
        local_only=False,
        clip_gain: float = 1.0,
    ) -> str:
        norm = os.path.abspath(file_path)
        stat = os.stat(norm)
        key = (norm, stat.st_size, stat.st_mtime_ns)
        base_audio = None
        output = None
        if not local_only:
            output, base_audio = self._get_track(key, norm, output_sr, base_audio)
        monitor = None
        if monitor_sr is not None:
            if output is not None and int(monitor_sr) == int(output_sr):
                monitor = output
            else:
                monitor, base_audio = self._get_track(key, norm, monitor_sr, base_audio)
        elif output is None:
            _, base_audio = self._get_track(key, norm, TARGET_SR, base_audio)
        gain = max(0.1, min(2.5, float(clip_gain)))
        with self._lock:
            prev_source, self._app_source = self._app_source, None
            self._local_only = local_only
            self._clip_gain = gain
            self._tracks[:] = [output, monitor]
            self._track_srs[:] = [int(output_sr or TARGET_SR), int(monitor_sr or TARGET_SR)]
            self._cursors[:] = [0, 0]
            self._fade_samples[:] = [0, 0]
            self._fade_total[:] = [0, 0]
            self._current_path = norm
            self._playback_id = playback_id
        if prev_source is not None:
            prev_source.close()
        return os.path.basename(norm)

    def use_app_audio(self, source, name, playback_id):
        with self._lock:
            prev_source = self._app_source
            self._app_source = source
            self._tracks[:] = [None, None]
            self._cursors[:] = [0, 0]
            self._local_only = False
            self._current_path = name
            self._playback_id = playback_id
        if prev_source is not None and prev_source is not source:
            prev_source.close()

    def detach_track(self, *, monitor: bool, playback_id=None):
        """Clear a track under _lock without blocking on closing any AppAudioStream."""
        source = None
        with self._lock:
            if playback_id is not None and self._playback_id != playback_id:
                return None
            track = int(bool(monitor))
            self._tracks[track] = None
            self._cursors[track] = 0
            if not monitor:
                source, self._app_source = self._app_source, None
        return source

    def finish_track(self, *, monitor: bool, playback_id=None) -> None:
        source = self.detach_track(monitor=monitor, playback_id=playback_id)
        if source is not None:
            source.close()

    def stop(self, *, fade: bool = False) -> None:
        source = None
        with self._lock:
            source, self._app_source = self._app_source, None
            if fade and any(t is not None for t in self._tracks):
                # Smooth ~35 ms fade-out scaled to each track's actual device sample rate.
                for idx in (0, 1):
                    if self._tracks[idx] is not None:
                        ramp = max(64, int(self._track_srs[idx] * 0.035))
                        self._fade_samples[idx] = ramp
                        self._fade_total[idx] = ramp
                self._current_path = None
                self._playback_id = None
            else:
                self._tracks[:] = [None, None]
                self._cursors[:] = [0, 0]
                self._fade_samples[:] = [0, 0]
                self._fade_total[:] = [0, 0]
                self._local_only = False
                self._clip_gain = 1.0
                self._current_path = None
                self._playback_id = None
        if source is not None:
            source.close()

    @property
    def is_playing(self) -> bool:
        return self.current_path is not None

    @property
    def current_path(self) -> str | None:
        return self.playback_state()[1]

    def playback_state(self):
        with self._lock:
            source = self._app_source
            playing = (
                source.active
                if source is not None
                else any(track is not None for track in self._tracks)
            )
            path = self._current_path if playing else None
            return self._playback_id, path

    def pull_frames(self, num_frames: int, *, monitor=False) -> np.ndarray | None:
        """Pull float32 samples at the output rate, or None when idle."""
        with self._lock:
            source = self._app_source
            volume = self.volume
        if source is not None:
            # The selected app already plays to its local headphones/speakers.
            return source.pull_frames(num_frames, volume) if not monitor and source.active else None

        with self._lock:
            track = int(monitor)
            audio = self._tracks[track]
            if audio is None:
                return None
            start = self._cursors[track]
            if start >= audio.size:
                self._tracks[track] = None
                self._fade_samples[track] = 0
                return None
            end = start + num_frames
            chunk = audio[start:end]
            self._cursors[track] = end
            audible = self._local_only or not monitor or self.monitor_enabled
            effective_vol = self.volume * self._clip_gain
            fade_rem = self._fade_samples[track]
            fade_tot = self._fade_total[track]
            if fade_rem > 0:
                used = min(chunk.size, fade_rem)
                self._fade_samples[track] = fade_rem - used
                if self._fade_samples[track] <= 0:
                    self._tracks[track] = None
                    self._cursors[track] = 0

        if not audible:
            return None
        out = np.zeros(num_frames, dtype=np.float32)
        if fade_rem > 0 and fade_tot > 0:
            used = min(chunk.size, fade_rem)
            if used > 0:
                env = np.linspace(
                    fade_rem / float(fade_tot),
                    max(0, fade_rem - used) / float(fade_tot),
                    used,
                    endpoint=False,
                    dtype=np.float32,
                )
                np.multiply(chunk[:used], env * effective_vol, out=out[:used])
        else:
            np.multiply(chunk, effective_vol, out=out[: chunk.size])
        return out


def soft_mix(voice: np.ndarray, sfx: np.ndarray | None) -> np.ndarray:
    """Mix voice and Soundpad tracks with gentle soft-clipping to prevent harsh distortion."""
    if sfx is None:
        return np.clip(voice, -1.0, 1.0)
    mixed = voice + sfx
    peak = float(np.max(np.abs(mixed))) if mixed.size else 0.0
    if peak <= 0.95:
        return mixed
    amplitude = np.abs(mixed)
    excess = np.maximum(amplitude - 0.95, 0.0)
    return np.copysign(amplitude - excess + excess / (1 + 20 * excess), mixed)
