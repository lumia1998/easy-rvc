"""Easy-RVC Realtime Audio + Soundpad IPC Daemon.

Communicates with the Rust GPUI frontend via JSON-Lines over stdin/stdout.
Uses trimmed Applio RVC realtime worker + WASAPI audio I/O + Soundpad dual-track mixer.
"""

import gc
import json
import math
import os
import queue
import sys
import threading
import time
import traceback
from contextlib import suppress

ENGINE_DIR = os.path.dirname(os.path.abspath(__file__))
if ENGINE_DIR not in sys.path:
    sys.path.insert(0, ENGINE_DIR)
os.chdir(ENGINE_DIR)

_cache_root = os.environ.get("EASY_RVC_CACHE_DIR")
if not _cache_root and sys.platform == "win32":
    _local = os.environ.get("LOCALAPPDATA")
    if _local:
        _cache_root = os.path.join(_local, "EasyRVC", "cache")
if _cache_root:
    for setting, folder in (
        ("NUMBA_CACHE_DIR", "numba"),
        ("MIOPEN_USER_DB_PATH", "miopen-db"),
        ("MIOPEN_CUSTOM_CACHE_DIR", "miopen-kernels"),
    ):
        if setting not in os.environ:
            path = os.path.join(_cache_root, folder)
            os.makedirs(path, exist_ok=True)
            os.environ[setting] = path
    if "ROCFFT_RTC_CACHE_PATH" not in os.environ:
        rocfft_dir = os.path.join(_cache_root, "rocfft")
        os.makedirs(rocfft_dir, exist_ok=True)
        os.environ["ROCFFT_RTC_CACHE_PATH"] = os.path.join(rocfft_dir, "rocfft_cache.db")

# Inherited by spawned RVC worker: use fast MIOpen mode (when enabled) and suppress log spam on AMD ROCm.
# Keep MIOpen find-db and AMD COMGR disk caches ENABLED so cold starts never recompile kernels from scratch.
os.environ.setdefault("MIOPEN_FIND_MODE", "2")
os.environ.setdefault("MIOPEN_LOG_LEVEL", "0")
os.environ.setdefault("MIOPEN_ENABLE_LOGGING", "0")
os.environ.setdefault("DISABLE_ADDMM_CUDA_LT", "1")
os.environ.setdefault("PYTORCH_CUDA_ALLOC_CONF", "max_split_size_mb:64")

# Ensure UTF-8 stdio on Chinese/non-UTF8 Windows locales before anything reads/writes
for _stream in (sys.stdin, sys.stdout, sys.stderr):
    try:
        if hasattr(_stream, "reconfigure"):
            _stream.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass

# Suppress Windows modal crash/error dialogs for the headless audio daemon.
if sys.platform == "win32":
    with suppress(Exception):
        import ctypes as _ctypes

        _ctypes.windll.kernel32.SetErrorMode(0x0001 | 0x0002)

# Keep stdout strictly reserved for JSON-Lines IPC messages
_REAL_STDOUT = sys.stdout
sys.stdout = sys.stderr


def _safe_process_exit(code: int = 0) -> None:
    """Exit cleanly after flushing stdio; bypasses Windows ROCm rocblas.dll unload-order crash."""
    with suppress(Exception):
        _REAL_STDOUT.flush()
    with suppress(Exception):
        sys.stderr.flush()
    torch_mod = sys.modules.get("torch")
    if (
        sys.platform == "win32"
        and torch_mod is not None
        and getattr(getattr(torch_mod, "version", None), "hip", None) is not None
    ):
        with suppress(Exception):
            if torch_mod.cuda.is_available():
                torch_mod.cuda.synchronize()
        os._exit(code)
    sys.exit(code)

_REQUIRED_MODULES = (
    ("torchaudio", "torchaudio"),
    ("numpy", "numpy"),
    ("scipy", "scipy"),
    ("sounddevice", "sounddevice"),
    ("soundfile", "soundfile"),
    ("soxr", "soxr"),
    ("webrtcvad", "webrtcvad-wheels"),
    ("faiss", "faiss-cpu"),
    ("einops", "einops"),
    ("requests", "requests"),
    ("torchfcpe", "torchfcpe"),
    ("local_attention", "local-attention"),
    ("hyper_connections", "hyper-connections"),
)


def _display_drivers():
    if sys.platform != "win32":
        return []
    import winreg

    drivers = []
    path = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}"
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, path) as group:
        for i in range(winreg.QueryInfoKey(group)[0]):
            key = winreg.EnumKey(group, i)
            if not key.isdigit():
                continue
            with winreg.OpenKey(group, key) as adapter:
                values = {}
                for field in ("MatchingDeviceId", "DriverDesc", "DriverDate", "DriverVersion"):
                    with suppress(FileNotFoundError):
                        values[field] = winreg.QueryValueEx(adapter, field)[0]
                if values:
                    drivers.append((key, values))
    if not drivers:
        raise OSError("No display driver metadata")
    return sorted(drivers)


def _runtime_fingerprint():
    """Cheap invalidation check, never a substitute for the first GPU self-test."""
    import hashlib
    import importlib.util

    def stamp(path):
        path = os.path.realpath(path)
        stat = os.stat(path)
        return path, stat.st_size, stat.st_mtime_ns

    try:
        files = [stamp(__file__), stamp(sys.executable), stamp(sys._base_executable)]
        if sys.prefix != sys.base_prefix:
            files.append(stamp(os.path.join(sys.prefix, "pyvenv.cfg")))
        for name, _ in (("torch", "torch"), *_REQUIRED_MODULES):
            spec = importlib.util.find_spec(name)
            if spec is None or not spec.origin:
                return None
            files.append(stamp(spec.origin))
            if name == "torch":
                root = os.path.dirname(spec.origin)
                files.append(stamp(os.path.join(root, "version.py")))
                lib = os.path.join(root, "lib")
                for binary in sorted(os.listdir(lib)):
                    if binary.lower().endswith((".dll", ".so")):
                        files.append(stamp(os.path.join(lib, binary)))
        # Track standalone ROCm SDK runtime DLLs and reused-venv overlay hooks when present.
        for opt in ("_rocm_sdk_core", "_rocm_sdk_libraries", "rocm_bootstrap"):
            spec = importlib.util.find_spec(opt)
            if spec is not None and spec.origin:
                files.append(stamp(spec.origin))
                bin_dir = os.path.join(os.path.dirname(spec.origin), "bin")
                if os.path.isdir(bin_dir):
                    for binary in sorted(os.listdir(bin_dir)):
                        if binary.lower().endswith((".dll", ".so")):
                            files.append(stamp(os.path.join(bin_dir, binary)))
        site_dir = os.path.join(sys.prefix, "Lib", "site-packages")
        for overlay in ("easy_rvc_reused_torch.pth", "sitecustomize.py"):
            overlay_path = os.path.join(site_dir, overlay)
            if os.path.isfile(overlay_path):
                files.append(stamp(overlay_path))
        masks = [os.getenv(key) for key in ("CUDA_VISIBLE_DEVICES", "HIP_VISIBLE_DEVICES", "ROCR_VISIBLE_DEVICES")]
        data = json.dumps([sys.version, sys.base_prefix, files, masks, _display_drivers()], sort_keys=True)
        return hashlib.sha256(data.encode()).hexdigest()
    except Exception:
        # Missing interpreter, modules, metadata or driver access: force a full probe.
        return None


if __name__ == "__main__" and sys.argv[1:] == ["--runtime-fingerprint"]:
    print(f"Runtime fingerprint: {_runtime_fingerprint() or ''}", file=_REAL_STDOUT, flush=True)
    _safe_process_exit()

if __name__ == "__main__" and len(sys.argv) == 3 and sys.argv[1] in ("--check-runtime", "--inspect-torch"):
    _probe_fingerprint = _runtime_fingerprint()

if __name__ == "__main__" and len(sys.argv) == 3 and sys.argv[1] == "--inspect-torch":
    import importlib.util as _ilu

    def _run_early_inspect_torch(backend: str) -> None:
        import torch

        gpu_available = torch.cuda.is_available()
        cuda_build = getattr(torch.version, "cuda", None)
        rocm_build = getattr(torch.version, "hip", None)
        if not gpu_available:
            raise RuntimeError(
                "PyTorch cannot access a supported GPU. Please check your NVIDIA or AMD GPU driver."
            )
        if backend == "cuda" and (not cuda_build or rocm_build):
            raise RuntimeError("The installed PyTorch is not an NVIDIA CUDA build.")
        if backend == "rocm" and not rocm_build:
            raise RuntimeError("The installed PyTorch is not an AMD ROCm build.")

        signal = torch.ones((1, 1, 32), device="cuda")
        kernel = torch.ones((1, 1, 3), device="cuda")
        result = torch.nn.functional.conv1d(signal, kernel).mean().item()
        if not math.isclose(result, 3.0, rel_tol=1e-5):
            raise RuntimeError(f"Inference self-test returned an unexpected result: {result}")
        detected_backend = "rocm" if rocm_build else "cuda"
        name = torch.cuda.get_device_name(0)

        missing = [
            pkg_name
            for mod_name, pkg_name in _REQUIRED_MODULES
            if _ilu.find_spec(mod_name) is None
        ]
        ready = False
        if not missing:
            # Verify audio & ML imports in the same process to avoid paying PyTorch import twice.
            import sounddevice as _sd
            import torchaudio as _ta  # noqa: F401
            import torchfcpe as _tf  # noqa: F401
            import rvc.realtime.core  # noqa: F401
            from rvc.lib.utils import get_hubert_model_class as _get_hubert

            _sd.query_hostapis()
            _get_hubert()
            ready = True

        torch_file = os.path.abspath(getattr(torch, "__file__", ""))
        site_packages = os.path.dirname(os.path.dirname(torch_file)) if torch_file else ""
        payload = {
            "backend": detected_backend,
            "torch_version": str(torch.__version__),
            "gpu_name": str(name),
            "summary": f"PyTorch {torch.__version__} · {name}",
            "site_packages": site_packages,
            "missing": missing,
            "ready": ready,
            "fingerprint": _probe_fingerprint,
        }
        print(
            f"Torch inspect: {json.dumps(payload, ensure_ascii=False)}",
            file=_REAL_STDOUT,
            flush=True,
        )

    _run_early_inspect_torch(sys.argv[2])
    _safe_process_exit(0)

import numpy as np
try:
    import soxr as _soxr
except Exception:
    _soxr = None

from app_audio import AppAudioStream
from soundpad import SoundpadPlayer, TARGET_SR, soft_mix
from vad_filter import NoiseGateVAD

_IPC_LOCK = threading.Lock()


def emit(event: dict) -> None:
    line = json.dumps(event, ensure_ascii=True)
    with _IPC_LOCK:
        _REAL_STDOUT.write(line + "\n")
        _REAL_STDOUT.flush()


def log(msg: str) -> None:
    emit({"type": "log", "message": str(msg)})


# Latency presets mapped to (block_seconds, crossfade_seconds, extra_context_seconds)
LATENCY_PRESETS = {
    "fast": (0.16, 0.05, 0.35),
    "balanced": (0.28, 0.08, 0.50),
    "quality": (0.44, 0.10, 0.80),
}


_WASAPI_LOOKUP_CACHE: dict[str, object] = {}


def _wasapi_lookup_fn(sd):
    libname = getattr(sd, "_libname", None)
    if not libname:
        return None
    key = str(libname)
    if key not in _WASAPI_LOOKUP_CACHE:
        import ctypes as ct

        try:
            lookup = ct.CDLL(key).PaWasapi_GetIMMDevice
            lookup.argtypes = (ct.c_int, ct.POINTER(ct.c_void_p))
            lookup.restype = ct.c_int
        except (AttributeError, OSError, TypeError, ValueError):
            lookup = None
        _WASAPI_LOOKUP_CACHE[key] = lookup
    return _WASAPI_LOOKUP_CACHE[key]


def _wasapi_endpoint_id(sd, index: int) -> str | None:
    """Read the MMDevice ID borrowed from PortAudio's current WASAPI enumeration."""
    if sys.platform != "win32":
        return None
    import ctypes as ct

    try:
        lookup = _wasapi_lookup_fn(sd)
        if lookup is None:
            return None
        device = ct.c_void_p()
        if lookup(index, ct.byref(device)) != 0 or not device.value:
            return None
        # IMMDevice::GetId is slot 5 after IUnknown, Activate and OpenPropertyStore.
        # Only the returned LPWSTR is ours; PortAudio owns the IMMDevice.
        table = ct.cast(device, ct.POINTER(ct.POINTER(ct.c_void_p))).contents
        get_id = ct.WINFUNCTYPE(ct.c_long, ct.c_void_p, ct.POINTER(ct.c_void_p))(table[5])
        result = ct.c_void_p()
        if get_id(device, ct.byref(result)) != 0 or not result.value:
            return None
        try:
            return ct.wstring_at(result)
        finally:
            ct.windll.ole32.CoTaskMemFree(result)
    except (AttributeError, OSError, TypeError, ValueError):
        return None


def _find_device_by_name(sd, name: str | None, kind: str, endpoint_id: str | None = None) -> int | None:
    """Resolve a sounddevice index preferring WASAPI host API."""
    devices = sd.query_devices()
    hostapis = sd.query_hostapis()

    def api_rank(d) -> int:
        api_name = hostapis[d["hostapi"]]["name"].upper()
        if "WASAPI" in api_name:
            return 0
        if "WDM-KS" in api_name:
            return 1
        if "DIRECTSOUND" in api_name:
            return 2
        return 3

    key = "max_input_channels" if kind == "input" else "max_output_channels"
    candidates = [
        (idx, d) for idx, d in enumerate(devices) if d.get(key, 0) > 0
    ]
    if kind == "monitor":
        candidates = [
            (idx, d) for idx, d in candidates
            if not any(tag in d["name"].lower() for tag in ("vb-audio", "cable ", "easy-rvc"))
        ]
    candidates.sort(key=lambda pair: api_rank(pair[1]))

    if endpoint_id:
        # PortAudio indices can change on every reinitialization. Never map a
        # missing endpoint to a similarly named mic (even an exact duplicate).
        # Fall back to strict name matching only when PortAudio cannot resolve
        # any WASAPI endpoint IDs at all (e.g. an external Conda PortAudio DLL).
        resolved_any = False
        for idx, d in candidates:
            if api_rank(d) != 0:
                continue
            ep = _wasapi_endpoint_id(sd, idx)
            if ep is not None:
                resolved_any = True
                if ep == endpoint_id:
                    return idx
        if resolved_any or not name:
            return None

    if name:
        target = name.casefold()
        exact = [(idx, api_rank(d)) for idx, d in candidates if d["name"].casefold() == target]
        if kind == "input":
            if not exact or (len(exact) > 1 and exact[0][1] == exact[1][1]):
                return None
            return exact[0][0]
        if exact:
            return exact[0][0]
        for idx, d in candidates:
            if target in d["name"].casefold() or d["name"].casefold() in target:
                return idx

    # Default fallback:
    # - input: skip virtual cables & dummy mics
    # - output: pick VB-CABLE internal render endpoint (skip 16ch)
    # - monitor: pick real physical headset/speaker (skip virtual cables)
    def is_virtual_or_streaming(low: str) -> bool:
        return any(
            tag in low
            for tag in (
                "cable output",
                "vb-audio",
                "easy-rvc",
                "(mic device)",
                "virtual",
                "uu远程",
                "pico",
                "streaming speaker",
                "streaming microphone",
                "vdvad",
                "oculus",
                "alvr",
                "todesk",
                "sunlogin",
                "parsec",
                "steam",
                "voicemeeter",
                "stereo mix",
                "立体声混音",
            )
        )

    if kind == "input":
        for idx, d in candidates:
            if not is_virtual_or_streaming(d["name"].lower()):
                return idx
    elif kind == "monitor":
        for idx, d in candidates:
            low = d["name"].lower()
            if "cable " not in low and not is_virtual_or_streaming(low):
                return idx
    else:
        for idx, d in candidates:
            low = d["name"].lower()
            if "16ch" not in low and ("cable input" in low or "easy-rvc" in low):
                return idx

    return None


_ML_IMPORTS_DONE = False


def _ensure_ml_imports(progress_cb=None) -> None:
    """Pre-import PyTorch/ROCm, FAISS, and HuggingFace HubertModel on the main thread
    BEFORE starting PortAudio WASAPI streams and blocking on piped stdin.
    Prevents a Windows DLL loader-lock deadlock inside faiss._swigfaiss."""
    global _ML_IMPORTS_DONE
    if _ML_IMPORTS_DONE:
        return
    if progress_cb is not None:
        progress_cb("正在初始化 PyTorch / GPU 运行时...")
    import rvc.realtime.core  # noqa: F401 - preload PyTorch and FAISS
    if progress_cb is not None:
        progress_cb("正在加载 HuBERT 语音编码组件...")
    from rvc.lib.utils import get_hubert_model_class

    get_hubert_model_class()
    _ML_IMPORTS_DONE = True


class AudioRingBuffer:
    """Thread-safe float32 FIFO bridging producers to WASAPI callback sizes."""

    def __init__(self, max_samples: int = 96000, preroll_samples: int = 0, channels: int = 1):
        self._lock = threading.Lock()
        self._buf = np.empty((max(4800, int(max_samples)), channels), dtype=np.float32)
        self._preroll = preroll_samples
        self._head = self._size = 0

    def clear(self) -> None:
        with self._lock:
            self._head = self._size = 0

    def has_audio(self) -> bool:
        with self._lock:
            return self._size > 0

    def write(self, samples: np.ndarray) -> None:
        if samples is None or samples.size == 0:
            return
        arr = np.asarray(samples, dtype=np.float32).reshape(-1, self._buf.shape[1])
        capacity = self._buf.shape[0]
        arr = arr[-capacity:]
        with self._lock:
            if not self._size and self._preroll:
                self._head = 0
                self._size = min(self._preroll, capacity - len(arr))
                self._buf[: self._size].fill(0)
            tail = (self._head + self._size) % capacity
            first = min(len(arr), capacity - tail)
            self._buf[tail : tail + first] = arr[:first]
            self._buf[: len(arr) - first] = arr[first:]
            self._size += len(arr)
            if self._size > capacity:
                self._head = (self._head + self._size - capacity) % capacity
                self._size = capacity

    def read_into(self, out: np.ndarray) -> None:
        capacity = self._buf.shape[0]
        with self._lock:
            count = min(out.shape[0], self._size)
            first = min(count, capacity - self._head)
            out[:first] = self._buf[self._head : self._head + first]
            out[first:count] = self._buf[: count - first]
            self._head = (self._head + count) % capacity
            self._size -= count
        out[count:].fill(0)


def _read_model_vram_mb() -> float:
    """Return GPU VRAM (in MB) reserved by this process's PyTorch/ROCm RVC model."""
    torch_mod = sys.modules.get("torch")
    if torch_mod is None:
        return 0.0
    try:
        if torch_mod.cuda.is_available():
            return round(float(torch_mod.cuda.memory_reserved()) / (1024.0 * 1024.0), 1)
    except Exception:
        pass
    return 0.0


_MODEL_LOCK = threading.Lock()


def _release_gpu_memory():
    """Called under _MODEL_LOCK only after the last model has finished using BLAS."""
    pipeline = sys.modules.get("rvc.realtime.pipeline")
    if pipeline is not None:
        pipeline.clear_runtime_caches()
    torch = sys.modules.get("torch")
    if torch is None or not torch.cuda.is_initialized():
        return
    gc.collect()
    # ROCm and CUDA may retain BLAS scratch buffers per stream even after empty_cache.
    # Older PyTorch builds do not expose the optional workspace cleanup hook.
    try:
        torch.cuda.synchronize()
        clear = getattr(torch._C, "_cuda_clearCublasWorkspaces", None)
        if callable(clear):
            clear()
    except Exception as error:
        log(f"BLAS workspace cleanup skipped: {error}")
    with suppress(Exception):
        torch.cuda.empty_cache()


class _StreamResampler:
    """Stateful streaming resampler backed by soxr.ResampleStream with fallback."""

    def __init__(self, src_sr: int, dst_sr: int, fallback=None):
        self.src_sr = int(src_sr)
        self.dst_sr = int(dst_sr)
        self._fallback = fallback
        self._stream = None
        self._discontinuity = False
        self._init_stream()

    def _init_stream(self) -> None:
        self._stream = None
        if self.src_sr != self.dst_sr and _soxr is not None:
            try:
                self._stream = _soxr.ResampleStream(
                    self.src_sr, self.dst_sr, 1, dtype="float32", quality="LQ"
                )
            except Exception:
                self._stream = None

    def consume_discontinuity(self) -> bool:
        flag = self._discontinuity
        self._discontinuity = False
        return flag

    def reset(self) -> None:
        self._discontinuity = False
        if self._stream is not None:
            try:
                self._stream.clear()
                return
            except Exception:
                pass
        self._init_stream()

    def flush(self) -> np.ndarray:
        if self.src_sr == self.dst_sr or self._stream is None:
            return np.empty(0, dtype=np.float32)
        try:
            out = self._stream.resample_chunk(np.empty(0, dtype=np.float32), last=True)
            self.reset()
            return np.asarray(out, dtype=np.float32).reshape(-1)
        except Exception:
            self._stream = None
            self._discontinuity = True
            return np.empty(0, dtype=np.float32)

    def process(self, data: np.ndarray) -> np.ndarray:
        if data is None or data.size == 0:
            return np.empty(0, dtype=np.float32)
        if self.src_sr == self.dst_sr:
            return np.asarray(data, dtype=np.float32)
        arr = np.ascontiguousarray(data, dtype=np.float32)
        if self._stream is not None:
            try:
                out = self._stream.resample_chunk(arr, last=False)
                return np.asarray(out, dtype=np.float32).reshape(-1)
            except Exception:
                self._stream = None
                self._discontinuity = True
        if self._fallback is not None:
            return self._fallback(arr, self.src_sr, self.dst_sr)
        n = int(round(arr.size * self.dst_sr / float(self.src_sr)))
        if n <= 0:
            return np.empty(0, dtype=np.float32)
        x_old = np.linspace(0.0, 1.0, arr.size, endpoint=False)
        x_new = np.linspace(0.0, 1.0, n, endpoint=False)
        return np.interp(x_new, x_old, arr).astype(np.float32)


class _Decimator3x:
    """Stateful linear-phase 3:1 polyphase FIR decimator (48 kHz -> 16 kHz).

    Guarantees exact `len(chunk) // 3` output length on every block (including
    block 0) with >100 dB passband SNR, >125 dB alias rejection, ~1.3 ms group
    delay, and zero chunk-boundary discontinuities.
    """

    _NTAPS = 127  # 6*21 + 1 -> exact integer 21-sample delay at 16 kHz
    _K = (_NTAPS - 1) // 3
    history_out = _K  # 42 output samples touched by previous-block filter history
    _TAPS_INIT = False
    _P0 = _P1 = _P2 = None

    @classmethod
    def _ensure_taps(cls) -> None:
        if cls._TAPS_INIT:
            return
        m = np.arange(cls._NTAPS, dtype=np.float64) - (cls._NTAPS - 1) / 2.0
        cutoff = 0.945 / 3.0
        h = cutoff * np.sinc(cutoff * m) * np.kaiser(cls._NTAPS, 10.0)
        h = (h / h.sum()).astype(np.float32)
        hr = h[::-1].copy()
        cls._P0 = hr[0::3].copy()
        cls._P1 = hr[1::3].copy()
        cls._P2 = hr[2::3].copy()
        cls._TAPS_INIT = True

    def __init__(self) -> None:
        self._ensure_taps()
        self._hist = np.zeros(self._NTAPS - 1, dtype=np.float32)

    def reset(self) -> None:
        self._hist.fill(0.0)

    def process(self, chunk: np.ndarray) -> np.ndarray:
        arr = np.asarray(chunk, dtype=np.float32).reshape(-1)
        if arr.size == 0:
            return np.empty(0, dtype=np.float32)
        buf = np.concatenate((self._hist, arr))
        self._hist = buf[-(self._NTAPS - 1) :].copy()
        n_out = arr.size // 3
        k = self._K
        return (
            np.correlate(buf[0 : 3 * (n_out + k) : 3], self._P0, mode="valid")
            + np.correlate(buf[1 : 3 * (n_out + k - 1) + 1 : 3], self._P1, mode="valid")
            + np.correlate(buf[2 : 3 * (n_out + k - 1) + 2 : 3], self._P2, mode="valid")
        ).astype(np.float32, copy=False)


class VoiceWorker:
    """Process captured blocks and publish them in order to the playback FIFOs."""

    def __init__(self, engine, model_options, import_error=None):
        self.engine = engine
        self.model_options = model_options
        self.import_error = import_error
        self.stopped = threading.Event()
        self.sequence = 0
        self.block_size = engine._block_frame
        self.input_rate = engine._input_sr
        self.output_rate = engine._output_sr
        self.monitor_rate = engine._mon_sr
        if self.input_rate == TARGET_SR:
            queue_size = 2
        else:
            in_block = getattr(engine, "_input_block", None)
            cb_frames = in_block if in_block else max(256, round(self.input_rate * 0.02))
            block_sec = self.block_size / float(TARGET_SR)
            cb_sec = cb_frames / float(self.input_rate)
            queue_size = max(2, math.ceil(block_sec / cb_sec) * 2)
        self.inputs = queue.Queue(maxsize=queue_size)
        self.output = engine._out_buf
        self.monitor = engine._mon_buf
        self.gate = engine._gate
        self._in_resampler = _StreamResampler(self.input_rate, TARGET_SR, engine._resample)
        self._out_resampler = _StreamResampler(TARGET_SR, self.output_rate, engine._resample)
        self._mon_resampler = _StreamResampler(TARGET_SR, self.monitor_rate, engine._resample)
        self._decimator_16k = _Decimator3x()
        self._in_residual = np.empty(0, dtype=np.float32)
        self.last_metrics = 0.0
        self._inactive_since = {}
        self.model_ready = False
        self.monitor_stalled = False
        self.last_finished = None
        self._completion_lock = threading.Lock()
        self.vram_mb = 0.0
        self.thread = threading.Thread(target=self.run, daemon=True, name="easy-rvc-voice")

    def submit(self, data, overflow, inputs=None):
        if inputs is None:
            inputs = self.inputs
        self.sequence += 1
        item = (self.sequence, data.copy(), overflow)
        try:
            inputs.put_nowait(item)
        except queue.Full:
            # A retired endpoint may still finish copying one last block.
            with suppress(queue.Empty):
                inputs.get_nowait()
            with suppress(queue.Full):
                inputs.put_nowait(item)

    def stop(self):
        self.stopped.set()
        if self.thread.ident is not None:
            self.thread.join(timeout=0.25)

    def run(self):
        if self.model_options is not None and self.import_error is None:
            # A stopped session may still be unwinding a GPU kernel or load.
            acquired = _MODEL_LOCK.acquire(blocking=False)
            if not acquired:
                self.engine.worker_event(
                    self,
                    {
                        "type": "model_progress",
                        "stage": "loading",
                        "detail": "正在等待上一轮模型卸载完成...",
                    },
                )
                while not self.stopped.is_set():
                    if _MODEL_LOCK.acquire(timeout=0.2):
                        acquired = True
                        break
            if not acquired:
                return
            try:
                # Only a live successor actually taking the model lock may
                # supersede delayed cleanup. A soundboard never owns this lock.
                with self.engine._state_lock:
                    if self.stopped.is_set() or self.engine._voice_worker is not self:
                        return
                    self.engine._cleanup_ticket = None
                try:
                    self.run_model()
                except InterruptedError:
                    return
                except Exception as error:
                    if not self.stopped.is_set():
                        self.model_failed(error)
                finally:
                    gc.collect()
                    torch_mod = sys.modules.get("torch")
                    if torch_mod is not None:
                        with suppress(Exception):
                            torch_mod.cuda.empty_cache()
                    self.vram_mb = 0.0
            finally:
                _MODEL_LOCK.release()
        elif self.import_error is not None:
            self.model_failed(self.import_error)

        self.process_inputs(None)

    def run_model(self):
        from rvc.realtime.core import VoiceChanger

        def _report(stage: str, detail: str):
            if not self.stopped.is_set():
                self.engine.worker_event(
                    self,
                    {"type": "model_progress", "stage": stage, "detail": detail},
                )

        _report("loading", "正在初始化模型加载流水线...")
        vc = VoiceChanger(
            **self.model_options,
            progress_cb=lambda detail: _report("loading", detail),
            cancel_event=self.stopped,
        )
        try:
            if self.stopped.is_set():
                return
            _report("warming_up", "正在预热 GPU 推理图...")
            vc.warmup(
                index_rate=self.engine.effective_index_rate,
                protect=0.33,
                progress_cb=lambda detail: _report("warming_up", detail),
                cancel_event=self.stopped,
            )
            # Drop mic samples captured during model loading.
            while not self.stopped.is_set():
                try:
                    self.inputs.get_nowait()
                except queue.Empty:
                    break
            if self.stopped.is_set():
                return
            self.vram_mb = _read_model_vram_mb()
            self.model_ready = True
            self.engine.worker_event(self, {
                "type": "state", "running": True, "rvc_ready": True,
                "model_vram_mb": self.vram_mb, "message": "变声模型已就绪",
            })
            self.engine.worker_event(self, {"type": "model_progress", "stage": "ready"})
            self.process_inputs(vc)
        finally:
            with suppress(Exception):
                vc.close()

    def model_failed(self, error):
        self.output.clear()
        self.monitor.clear()
        detail = str(error).strip()
        if isinstance(error, EOFError):
            detail = ""
        self.engine.worker_event(self, {
            "type": "state", "running": True, "rvc_ready": False,
            "model_vram_mb": 0.0, "message": "变声模型出错",
        })
        self.engine.worker_event(self, {
            "type": "model_progress", "stage": "failed", "message": detail,
        })

    def _reset_resamplers(self) -> None:
        self._in_resampler.reset()
        self._in_residual = np.empty(0, dtype=np.float32)
        self._decimator_16k.reset()
        self._out_resampler.reset()
        self._mon_resampler.reset()

    def process_inputs(self, vc):
        engine = self.engine
        last_sequence = None
        last_rate = None
        rms_db, gated, perf_ms = -90.0, True, 0.0
        converter_active = False
        voice_was_enabled = False
        output_active = False
        mon_active = False
        binding = self.inputs
        while not self.stopped.is_set():
            if engine._lost_kind:
                self.stopped.wait(0.05)
                continue
            # The IPC thread only publishes new queues/buffers. Rebuild state
            # here, on the inference owner, after any old block has drained.
            if binding is not self.inputs or self.output is not engine._out_buf:
                with engine._state_lock:
                    binding = self.inputs
                    self.output, self.gate = engine._out_buf, engine._gate
                    self.input_rate, self.output_rate = engine._input_sr, engine._output_sr
                self._in_resampler = _StreamResampler(self.input_rate, TARGET_SR, engine._resample)
                self._out_resampler = _StreamResampler(TARGET_SR, self.output_rate, engine._resample)
                self._decimator_16k.reset()
                self._in_residual = np.empty(0, dtype=np.float32)
                last_sequence, rms_db, gated, perf_ms = None, -90.0, True, 0.0
                converter_active = output_active = False
                if vc is not None:
                    vc.reset()
            if self.monitor is not engine._mon_buf:
                self.monitor, self.monitor_rate = engine._mon_buf, engine._mon_sr
                self._mon_resampler = _StreamResampler(TARGET_SR, self.monitor_rate, engine._resample)
                mon_active = False
            rate = engine.effective_index_rate
            if vc is not None and rate != last_rate:
                vc.prepare_index(rate)
                last_rate = rate
            try:
                sequence, data, overflow = binding.get(timeout=0.05)
                if binding is not self.inputs or engine._lost_kind:
                    continue
            except queue.Empty:
                self.emit_metrics(rms_db, gated, perf_ms)
                continue
            if self.stopped.is_set():
                break

            discontinuity = overflow or (last_sequence is not None and sequence != last_sequence + 1)
            if discontinuity:
                self._reset_resamplers()
                output_active = False
                mon_active = False
                if vc is not None and (engine.voice_enabled or converter_active):
                    vc.reset()

            mono = data[:, 0] if data.shape[1] == 1 else data.mean(axis=1)
            if self.input_rate == TARGET_SR:
                audio = np.asarray(mono, dtype=np.float32)[: self.block_size]
                if audio.size < self.block_size:
                    audio = np.pad(audio, (0, self.block_size - audio.size))
                chunks = (audio,)
            else:
                resampled = self._in_resampler.process(mono)
                if self._in_resampler.consume_discontinuity():
                    self._in_residual = np.empty(0, dtype=np.float32)
                    self._decimator_16k.reset()
                    if vc is not None and (engine.voice_enabled or converter_active):
                        vc.reset()
                if self._in_residual.size:
                    buf = np.concatenate((self._in_residual, resampled))
                else:
                    buf = resampled
                chunks = []
                offset = 0
                while buf.size - offset >= self.block_size:
                    chunks.append(buf[offset : offset + self.block_size])
                    offset += self.block_size
                self._in_residual = (
                    buf[offset:].copy() if offset < buf.size else np.empty(0, dtype=np.float32)
                )

            last_sequence = sequence
            if not chunks:
                self.emit_metrics(rms_db, gated, perf_ms)
                continue

            for audio in chunks:
                if self.stopped.is_set():
                    break
                if TARGET_SR == 48000 and audio.size >= 3 and audio.size % 3 == 0:
                    audio_16k = self._decimator_16k.process(audio)
                    skip = self._decimator_16k.history_out
                    gate_audio = audio_16k[skip:] if audio_16k.size > skip else audio_16k
                else:
                    audio_16k = engine._resample(audio, TARGET_SR, 16000)
                    gate_audio = audio_16k
                allowed, rms_db = self.gate.check(gate_audio)
                gated = not allowed
                voice = None
                if engine.voice_enabled and vc is not None:
                    voice_was_enabled = True
                    if allowed:
                        start = time.perf_counter()
                        try:
                            voice, _ = vc.process_audio(
                                audio,
                                f0_up_key=engine.pitch,
                                index_rate=rate,
                                protect=0.33,
                                audio_16k=audio_16k,
                            )
                        except TypeError:
                            voice, _ = vc.process_audio(
                                audio, f0_up_key=engine.pitch, index_rate=rate, protect=0.33
                            )
                        perf_ms = (time.perf_counter() - start) * 1000
                        if not np.isfinite(voice).all():
                            raise RuntimeError("变声输出包含无效采样")
                    else:
                        had_tail = getattr(vc, "_tail_remaining", 0) > 0
                        tail_audio = vc.process_silence(self.block_size)
                        if had_tail:
                            voice = tail_audio
                    converter_active = True
                    now_vram = time.monotonic()
                    if now_vram - getattr(self, "_last_vram_poll", 0.0) >= 1.0:
                        self._last_vram_poll = now_vram
                        self.vram_mb = _read_model_vram_mb()
                else:
                    perf_ms = 0.0
                    if converter_active:
                        vc.reset()
                        converter_active = False
                        self._reset_resamplers()
                        output_active = False
                        mon_active = False
                    if not engine.voice_enabled and voice_was_enabled:
                        self._reset_resamplers()
                        output_active = False
                        mon_active = False
                        voice_was_enabled = False
                    if engine.voice_enabled and self.model_options is None:
                        voice_was_enabled = True
                        if allowed:
                            voice = audio

                # Avoid playing a late result after several newer blocks arrived.
                if self.sequence - sequence > self.inputs.maxsize:
                    if converter_active:
                        vc.reset()
                    if output_active:
                        self._out_resampler.reset()
                        output_active = False
                    if mon_active:
                        self._mon_resampler.reset()
                        mon_active = False
                    break
                if not self.stopped.is_set() and engine.voice_enabled and voice is not None:
                    if engine._out_stream is not None:
                        self.output.write(self._out_resampler.process(voice))
                        output_active = True
                    if engine.monitor_enabled and engine._mon_stream is not None:
                        self.monitor.write(self._mon_resampler.process(voice))
                        mon_active = True
                    elif mon_active:
                        self._mon_resampler.reset()
                        mon_active = False
                elif not self.stopped.is_set() and engine.voice_enabled:
                    if output_active:
                        tail = self._out_resampler.flush()
                        if tail.size:
                            self.output.write(tail)
                        output_active = False
                    if mon_active:
                        if engine.monitor_enabled and engine._mon_stream is not None:
                            tail = self._mon_resampler.flush()
                            if tail.size:
                                self.monitor.write(tail)
                        else:
                            self._mon_resampler.reset()
                        mon_active = False
                else:
                    if output_active:
                        self._out_resampler.reset()
                        output_active = False
                    if mon_active:
                        self._mon_resampler.reset()
                        mon_active = False
            if binding is self.inputs:
                self.emit_metrics(rms_db, gated, perf_ms)

    @staticmethod
    def _is_stream_active(stream) -> bool:
        if stream is None:
            return False
        try:
            return bool(stream.active)
        except Exception:
            return False

    def _lost_device(self, now):
        engine = self.engine
        # Keep optional monitoring independent from the live virtual output. A VAD
        # pause still produces callbacks, so never use signal level as a heartbeat.
        for kind, stream in (("input", engine._in_stream), ("output", engine._out_stream),
                             ("monitor", engine._mon_stream)):
            last = engine._last_callback.get(kind)
            if last is None or (kind == "monitor" and "output" in engine._last_callback):
                continue
            if not self._is_stream_active(stream):
                if now - self._inactive_since.setdefault(kind, now) >= 0.35:
                    return kind
            else:
                self._inactive_since.pop(kind, None)
                if now - last > max(1.5, self.block_size * 4 / TARGET_SR):
                    return kind
        return None

    def watch_streams(self):
        # Loading, warm-up and inference can all block the metrics loop.
        # Hold the session lock while querying PortAudio so stop cannot close
        # the native stream underneath an active-property read.
        while not self.stopped.wait(0.1):
            with self.engine._state_lock:
                if self.engine._voice_worker is not self:
                    return
                if not self.engine.running:
                    continue
                now = time.monotonic()
                lost = self._lost_device(now)
                request = self.engine._request_id
                if "output" in self.engine._last_callback and "monitor" in self.engine._last_callback:
                    stalled = self._monitor_dead(now)
                    if self.monitor_stalled != stalled:
                        self.monitor_stalled = stalled
                        self.engine.stream_event({"type": "monitor_status", "stalled": stalled})
            if lost:
                self.engine.device_lost(self, lost, request)
            elif now - self.last_metrics > 0.2:
                # Loading and graph recapture must not block soundboard completion.
                self._playback_state(now)

    def _monitor_dead(self, now):
        last = self.engine._last_callback.get("monitor")
        return (not self._is_stream_active(self.engine._mon_stream)
                or (last is not None and now - last > 1.5))

    def _playback_state(self, now):
        # Only the metrics loop and watchdog contend here, never an audio callback.
        engine = self.engine
        with self._completion_lock:
            playback_id, path = engine.soundpad.playback_state()
            if path is not None:
                with engine._state_lock:
                    if self.stopped.is_set() or engine._voice_worker is not self:
                        return None, None
                    monitor_dead = self._monitor_dead(now)
                    output_dead = engine._out_stream is not None and not self._is_stream_active(engine._out_stream)
                if monitor_dead:
                    engine.soundpad.finish_track(monitor=True, playback_id=playback_id)
                if output_dead:
                    engine.soundpad.finish_track(monitor=False, playback_id=playback_id)
                playback_id, path = engine.soundpad.playback_state()
            if playback_id is not None and path is None and playback_id != self.last_finished:
                self.last_finished = playback_id
                engine.worker_event(self, {"type": "sfx_finished", "sfx_playback_id": playback_id})
            return playback_id, path

    def emit_metrics(self, rms_db, gated, perf_ms):
        now = time.monotonic()
        if now - self.last_metrics < 0.05:
            return
        self.last_metrics = now
        engine = self.engine
        if self.stopped.is_set():
            return
        playback_id, path = self._playback_state(now)
        engine.worker_event(self, {
            "type": "metrics", "rms_db": round(rms_db, 1), "gated": gated,
            "latency_ms": round(perf_ms, 1), "model_vram_mb": self.vram_mb,
            "sfx_playing": path is not None, "sfx_path": path, "sfx_playback_id": playback_id,
        })


class RealtimeAudioEngine:
    def __init__(self):
        self.soundpad = SoundpadPlayer()
        self._state_lock = threading.Lock()
        self._request_id = None
        self._last_callback = {}
        self._stream_tokens = {}
        self._lost_kind = None
        self._cleanup_ticket = None
        self.running = False
        self.voice_enabled = True
        self.monitor_enabled = False
        self.pitch = 0
        self.f0_method = "fcpe"
        self.index_rate = 0.5
        self.threshold_db = -45.0
        self.vad_enabled = True
        self.latency_mode = "balanced"
        self.model_path = ""
        self.index_path = ""

        self._in_stream = None
        self._out_stream = None
        self._mon_stream = None
        self._voice_worker = None
        self._out_buf = AudioRingBuffer(max_samples=int(TARGET_SR * 0.75))
        self._mon_buf = AudioRingBuffer(max_samples=int(TARGET_SR * 0.75))
        self._gate = NoiseGateVAD(sample_rate=16000, threshold_db=-45.0, vad_enabled=True)
        self._input_sr = TARGET_SR
        self._output_sr = TARGET_SR
        self._output_channels = 1
        self._mon_sr = TARGET_SR
        self._block_frame = int(TARGET_SR * 0.28)
        self._input_block = self._block_frame

    @property
    def effective_index_rate(self):
        return self.index_rate if self.index_path else 0.0

    def worker_event(self, worker, event):
        with self._state_lock:
            if self.running and self._voice_worker is worker:
                self.stream_event(event)

    def stream_event(self, event):
        emit({**event, "request_id": self._request_id})

    def device_lost(self, worker, kind, request=None):
        # The controller owns teardown/restart. Never join the worker on itself.
        with self._state_lock:
            if (not self.running or self._voice_worker is not worker
                    or (request is not None and request != self._request_id)):
                return
            self.running = False
            self._lost_kind = kind
            if not worker.model_ready:
                worker.stopped.set()
            self._out_buf.clear()
            self._mon_buf.clear()
            self.stream_event({"type": "device_lost", "device": kind, "running": False,
                               "retained": worker.model_ready})

    def _resample(self, data: np.ndarray, src_sr: int, dst_sr: int) -> np.ndarray:
        if src_sr == dst_sr or data.size == 0:
            return data
        if _soxr is not None:
            try:
                return _soxr.resample(data, src_sr, dst_sr, quality="HQ").astype(np.float32)
            except Exception:
                pass
        n = int(round(data.size * dst_sr / float(src_sr)))
        if n <= 0:
            return np.zeros(0, dtype=np.float32)
        x_old = np.linspace(0.0, 1.0, data.size, endpoint=False)
        x_new = np.linspace(0.0, 1.0, n, endpoint=False)
        return np.interp(x_new, x_old, data).astype(np.float32)

    def start(self, cfg: dict) -> None:
        # A soundboard does not need the previous model's GPU caches. If a
        # previous stop already scheduled cleanup, preserve that ticket.
        release = bool(self.model_path and not cfg.get("model_path") and self._cleanup_ticket is None)
        self.stop(emit_state=False, release_cache=release)
        self._request_id = cfg.get("request_id")
        if cfg.get("model_path"):
            self.stream_event({"type": "model_progress", "stage": "preparing"})
        import sounddevice as sd

        # Re-initialize PortAudio so newly unhidden WASAPI endpoints (VB-CABLE internal channel) are visible
        try:
            sd._terminate()
            sd._initialize()
        except Exception:
            pass

        hf_ep = str(cfg.get("hf_endpoint") or "").strip().rstrip("/")
        if hf_ep.startswith("https://"):
            os.environ["EASY_RVC_HF_ENDPOINT"] = hf_ep

        self.model_path = cfg.get("model_path", "") or ""
        self.index_path = cfg.get("index_path", "") or ""
        self.pitch = int(cfg.get("pitch", 0))
        self.f0_method = str(cfg.get("f0_method", "fcpe"))
        self.index_rate = float(cfg.get("index_rate", 0.5))
        self.latency_mode = cfg.get("latency_mode", "balanced")
        self.threshold_db = float(cfg.get("threshold_db", -45.0))
        self.vad_enabled = bool(cfg.get("vad_enabled", True))
        self.monitor_enabled = bool(cfg.get("monitor_enabled", False))
        self.voice_enabled = bool(cfg.get("voice_enabled", True))
        self.soundpad.volume = float(cfg.get("sfx_volume", 0.85))
        self.soundpad.monitor_enabled = bool(cfg.get("sfx_monitor", True))

        self._gate = NoiseGateVAD(
            sample_rate=16000,
            threshold_db=self.threshold_db,
            vad_enabled=self.vad_enabled,
        )

        block_sec, crossfade_sec, extra_sec = LATENCY_PRESETS.get(
            self.latency_mode, LATENCY_PRESETS["balanced"]
        )
        self._block_frame = max(4800, (int(TARGET_SR * block_sec) // 480) * 480)

        input_idx = (
            _find_device_by_name(sd, cfg.get("input_device"), "input", cfg.get("input_device_id"))
            if self.voice_enabled else None
        )
        virtual_output = bool(cfg.get("virtual_output", True))
        output_idx = (
            _find_device_by_name(
                sd,
                cfg.get("output_device") or "CABLE Input",
                "output",
                cfg.get("output_device_id"),
            )
            if virtual_output else None
        )
        monitor_idx = _find_device_by_name(
            sd, cfg.get("monitor_device"), "monitor", cfg.get("monitor_device_id")
        )

        if input_idx is None and self.voice_enabled:
            raise RuntimeError("未找到可用的物理麦克风输入设备。")
        if virtual_output and output_idx is None:
            raise RuntimeError("未找到虚拟声卡输出端点（请先安装 VB-CABLE）。")

        in_info = sd.query_devices(input_idx) if input_idx is not None else None
        out_info = sd.query_devices(output_idx) if output_idx is not None else None
        mon_info = sd.query_devices(monitor_idx) if (monitor_idx is not None and monitor_idx != output_idx) else None
        self._input_sr = int(in_info.get("default_samplerate") or TARGET_SR) if in_info else TARGET_SR
        self._output_sr = int(out_info.get("default_samplerate") or TARGET_SR) if out_info else TARGET_SR
        self._output_channels = min(2, int(out_info["max_output_channels"])) if out_info else 2
        self._mon_sr = int(mon_info.get("default_samplerate") or TARGET_SR) if mon_info is not None else TARGET_SR

        self._out_buf = self._new_audio_buffer(self._output_sr)
        self._mon_buf = self._new_audio_buffer(self._mon_sr)

        model_options = None
        import_error = None
        if self.model_path:
            model_options = dict(
                block_frame=self._block_frame,
                cross_fade_overlap_size=crossfade_sec,
                extra_convert_size=extra_sec,
                model_path=self.model_path,
                index_path=self.index_path,
                f0_method=self.f0_method if self.f0_method in ("fcpe", "rmvpe") else "fcpe",
                embedder_model="contentvec",
                silent_threshold=-90,
            )
            try:
                if not os.path.isfile(self.model_path):
                    raise FileNotFoundError(f"找不到变声模型：{self.model_path}")
                # Load ML native libraries before opening WASAPI on Windows.
                _ensure_ml_imports(
                    progress_cb=lambda detail: self.stream_event(
                        {"type": "model_progress", "stage": "preparing", "detail": detail}
                    )
                )
            except Exception as error:
                import_error = error

        self._input_block = (
            self._block_frame
            if self._input_sr == TARGET_SR
            else max(256, round(self._input_sr * 0.02))
        )
        self._stream_tokens = {kind: object() for kind in self._STREAM_FIELDS}
        if in_info is not None:
            self._in_stream = self._open_audio(sd, "input", input_idx, in_info,
                                               self._stream_tokens["input"], self._input_block)
        if out_info is not None:
            self._out_stream = self._open_audio(sd, "output", output_idx, out_info,
                                                self._stream_tokens["output"])
        if self._out_stream is not None:
            self._out_stream.start()
        if self._in_stream is not None:
            self._in_stream.start()

        if mon_info is not None:
            try:
                self._mon_stream = self._open_audio(sd, "monitor", monitor_idx, mon_info,
                                                    self._stream_tokens["monitor"])
                self._mon_stream.start()
            except Exception as error:
                if self._mon_stream is not None:
                    with suppress(Exception):
                        self._mon_stream.close()
                self._mon_stream = None
                mon_info = None
                log(f"自听设备打开失败：{error}")

        if self._out_stream is None and self._mon_stream is None:
            self.stop(emit_state=False)
            raise RuntimeError("未找到可用的本地播放设备，请检查耳机或扬声器。")

        now = time.monotonic()
        if self._in_stream is not None:
            self._last_callback["input"] = now
        if self._out_stream is not None:
            self._last_callback["output"] = now
        if self._mon_stream is not None:
            self._last_callback["monitor"] = now
        worker = VoiceWorker(self, model_options, import_error)
        with self._state_lock:
            self._voice_worker = worker
            self.running = True
        self.stream_event(
            {
                "type": "state",
                "running": True,
                "rvc_ready": False,
                "voice_enabled": self.voice_enabled,
                "input_device": in_info["name"] if in_info else None,
                "output_device": out_info["name"] if out_info else None,
                "monitor_device": mon_info["name"] if mon_info else None,
                "message": "正在加载变声模型..." if model_options else "音频引擎已启动",
            }
        )
        if self._out_stream is not None and monitor_idx is not None and self._mon_stream is None:
            worker.monitor_stalled = True
            self.stream_event({"type": "monitor_status", "stalled": True})
        threading.Thread(target=worker.watch_streams, daemon=True, name="easy-rvc-watch").start()
        worker.thread.start()

    _STREAM_FIELDS = {"input": "_in_stream", "output": "_out_stream", "monitor": "_mon_stream"}

    def _open_audio(self, sd, kind, index, info, token, blocksize=0):
        # Replacement streams start muted. The token becomes current only after
        # opening succeeds. Retired callbacks cannot write into the new queue.
        capture = kind == "input"
        frame_key = "max_input_channels" if capture else "max_output_channels"
        rate = int(info.get("default_samplerate") or TARGET_SR)

        def callback(data, frames, timing, status):
            worker = self._voice_worker
            inputs = worker.inputs if capture and worker is not None else None
            if self._stream_tokens.get(kind) is not token:
                if not capture:
                    data.fill(0)
                return
            if capture:
                self._last_callback["input"] = time.monotonic()
                if self.running and worker is not None:
                    worker.submit(data, getattr(status, "input_overflow", False), inputs)
            elif kind == "output":
                self._on_output(data, frames, timing, status)
            else:
                self._on_monitor(data, frames, timing, status)

        constructor = sd.InputStream if capture else sd.OutputStream
        return constructor(device=index, channels=min(2, int(info[frame_key])),
                           samplerate=rate, blocksize=blocksize, dtype="float32",
                           latency="low", callback=callback)

    @staticmethod
    def _retire_stream(stream):
        if stream is not None:
            with suppress(Exception):
                stream.stop()
            with suppress(Exception):
                stream.close()

    def _new_audio_buffer(self, rate):
        return AudioRingBuffer(
            max_samples=int(rate * self._block_frame * 2.5 / TARGET_SR),
            preroll_samples=rate // 50,
        )

    def rebind_audio(self, cfg):
        """Transactionally reopen one endpoint; never reload a live model."""
        import sounddevice as sd

        kind = cfg.get("device")
        request = cfg.get("request_id")
        prior = cfg.get("previous_request_id")
        if prior != self._request_id or not isinstance(request, int) or request <= (prior or 0):
            return
        worker = self._voice_worker
        token = object()
        fresh = None
        refresh = False
        try:
            if (kind not in self._STREAM_FIELDS or worker is None or worker.stopped.is_set()
                    or (self.model_path and not worker.model_ready)):
                raise RuntimeError("Audio session is no longer available")
            name, endpoint = cfg.get("name"), cfg.get("endpoint_id")
            detach = kind == "monitor" and not name and not endpoint and self._out_stream is not None
            if not detach:
                if not name and not endpoint:
                    raise RuntimeError("Missing audio endpoint")
                index = _find_device_by_name(sd, name, kind, endpoint)
                if index is None:
                    # Reinitializing PortAudio to discover a hot-plugged endpoint
                    # would invalidate every stream. Let the UI decide on restart.
                    refresh = True
                    raise RuntimeError("Audio endpoint is not in the PortAudio snapshot")
                info = sd.query_devices(index)
                name = info["name"]
                rate = int(info.get("default_samplerate") or TARGET_SR)
                block = self._block_frame if rate == TARGET_SR else max(256, round(rate * 0.02))
                fresh = self._open_audio(sd, kind, index, info, token, block if kind == "input" else 0)
                fresh.start()
            else:
                rate, name = TARGET_SR, None

            primary = kind != "monitor" or self._out_stream is None
            if primary:
                gate = NoiseGateVAD(sample_rate=16000, threshold_db=self.threshold_db,
                                    vad_enabled=self.vad_enabled)
                out_buf = self._new_audio_buffer(rate if kind == "output" else self._output_sr)
                sr = rate if kind == "input" else self._input_sr
                size = block if kind == "input" else self._input_block
                inputs = queue.Queue(maxsize=max(2, math.ceil(self._block_frame / TARGET_SR * sr / size) * 2))
            mon_buf = self._new_audio_buffer(rate if kind == "monitor" else self._mon_sr)
            retired_source = None
            with self._state_lock:
                if worker is not self._voice_worker or prior != self._request_id or worker.stopped.is_set():
                    raise RuntimeError("Audio session changed while opening device")
                if self._lost_kind and kind != self._lost_kind:
                    raise RuntimeError("Primary audio endpoint was lost")
                attr = self._STREAM_FIELDS[kind]
                old = getattr(self, attr)
                old_output_format = self._output_sr, self._output_channels
                self._stream_tokens.pop(kind, None)
                setattr(self, attr, fresh)
                if kind == "input":
                    self._input_sr, self._input_block = rate, block
                elif kind == "output":
                    self._output_sr, self._output_channels = rate, min(2, int(info["max_output_channels"]))
                else:
                    self._mon_sr = rate
                    worker.monitor_stalled = False
                # Detach incompatible soundpad tracks BEFORE enabling the new stream
                # callback so the replacement output never pulls mismatched channels/rate.
                if kind == "monitor":
                    self.soundpad.detach_track(monitor=True)
                elif kind == "output" and old_output_format != (self._output_sr, self._output_channels):
                    retired_source = self.soundpad.detach_track(monitor=False)
                self._mon_buf = mon_buf
                if primary:
                    self._out_buf, self._gate = out_buf, gate
                    worker.inputs = inputs
                self._request_id, self._lost_kind = request, None
                worker._inactive_since.pop(kind, None)
                if fresh is not None:
                    self._last_callback[kind] = time.monotonic()
                    self._stream_tokens[kind] = token
                else:
                    self._last_callback.pop(kind, None)
                self.running = True
                self.stream_event({"type": "audio_rebound", "device": kind, "name": name})
        except Exception as error:
            self._retire_stream(fresh)
            with self._state_lock:
                if prior == self._request_id:
                    self._request_id = request
                    self.stream_event({"type": "audio_rebind_failed", "running": self.running,
                                       "device": self._lost_kind or kind, "refresh": refresh,
                                       "message": str(error)})
            return
        self._retire_stream(old)
        if retired_source is not None:
            with suppress(Exception):
                retired_source.close()

    def _on_input(self, indata, frames, time_info, status):
        self._last_callback["input"] = time.monotonic()
        worker = self._voice_worker
        if self.running and worker is not None:
            worker.submit(indata, getattr(status, "input_overflow", False))

    def _render(self, outdata, monitor):
        if not self.running:
            outdata.fill(0)
            return
        if self.voice_enabled and (not monitor or self.monitor_enabled):
            (self._mon_buf if monitor else self._out_buf).read_into(outdata)
        else:
            outdata.fill(0)
        sfx = self.soundpad.pull_frames(outdata.shape[0], monitor=monitor)
        if sfx is not None:
            if sfx.ndim == 1:
                sfx_arr = sfx[:, None]
            elif sfx.shape[1] == outdata.shape[1] or sfx.shape[1] == 1:
                sfx_arr = sfx
            elif outdata.shape[1] == 1:
                sfx_arr = sfx.mean(axis=1, keepdims=True)
            else:
                sfx_arr = sfx[:, : outdata.shape[1]]
            outdata[:] = soft_mix(outdata, sfx_arr)
        else:
            np.clip(outdata, -1.0, 1.0, out=outdata)

    def _on_output(self, outdata, frames, time_info, status):
        self._last_callback["output"] = time.monotonic()
        self._render(outdata, monitor=False)

    def _on_monitor(self, outdata, frames, time_info, status):
        if "monitor" in self._last_callback:
            self._last_callback["monitor"] = time.monotonic()
        self._render(outdata, monitor=True)

    def play_sfx(
        self,
        path,
        playback_id=None,
        *,
        local_only=False,
        monitor=None,
        clip_gain: float = 1.0,
    ):
        if not self.running:
            raise RuntimeError("音频输出未启动，无法播放音效。")
        self.soundpad.stop()
        monitor_rate = self._mon_sr if self._mon_stream is not None else None
        if monitor is not None:
            self.soundpad.monitor_enabled = monitor
            if not monitor:
                monitor_rate = None
        if (local_only or monitor is True) and monitor_rate is None:
            raise RuntimeError("本地试听设备不可用，请检查耳机或扬声器。")
        if not local_only and self._out_stream is None:
            raise RuntimeError("虚拟麦克风输出未启动。")
        return self.soundpad.play(
            path,
            self._output_sr,
            monitor_rate,
            playback_id,
            local_only=local_only,
            clip_gain=clip_gain,
        )

    def play_app_audio(self, helper, pid, name, playback_id):
        if not self.running or self._out_stream is None:
            raise RuntimeError("音频输出未启动，无法接入应用。")
        self.soundpad.stop()
        buffer = AudioRingBuffer(
            max_samples=self._output_sr // 5,
            preroll_samples=self._output_sr // 50,
            channels=self._output_channels,
        )
        source = AppAudioStream(helper, pid, self._output_sr, self._output_channels, buffer)
        self.soundpad.use_app_audio(source, name, playback_id)

    def update(self, cfg: dict) -> None:
        if "pitch" in cfg:
            self.pitch = int(cfg["pitch"])
        if "index_rate" in cfg:
            self.index_rate = float(cfg["index_rate"])
        if "threshold_db" in cfg:
            self.threshold_db = float(cfg["threshold_db"])
            self._gate.threshold_db = self.threshold_db
        if "vad_enabled" in cfg:
            self.vad_enabled = bool(cfg["vad_enabled"])
            self._gate.vad_enabled = self.vad_enabled
        if "monitor_enabled" in cfg:
            self.monitor_enabled = bool(cfg["monitor_enabled"])
            if not self.monitor_enabled:
                self._mon_buf.clear()
        if "voice_enabled" in cfg:
            enabled = bool(cfg["voice_enabled"])
            if enabled and self.running and self._in_stream is None:
                raise RuntimeError("没有可用的麦克风输入")
            self.voice_enabled = enabled
            if not enabled:
                self._out_buf.clear()
                self._mon_buf.clear()
        if "sfx_volume" in cfg:
            self.soundpad.volume = float(cfg["sfx_volume"])
        if "sfx_monitor" in cfg:
            self.soundpad.monitor_enabled = bool(cfg["sfx_monitor"])

    def stop(self, request_id=None, *, emit_state=True, release_cache: bool = True) -> None:
        with self._state_lock:
            if release_cache:
                self._cleanup_ticket = None
                self.model_path = self.index_path = ""
            if request_id is not None:
                self._request_id = request_id
            self.running = False
            worker, self._voice_worker = self._voice_worker, None
            self._last_callback = {}
            self._stream_tokens = {}
            self._lost_kind = None
            if worker is not None:
                worker.stopped.set()
        for stream_attr in ("_in_stream", "_out_stream", "_mon_stream"):
            stream = getattr(self, stream_attr, None)
            if stream is not None:
                with suppress(Exception):
                    stream.stop()
                with suppress(Exception):
                    stream.close()
                setattr(self, stream_attr, None)
        if worker is not None:
            worker.stop()
        self.soundpad.stop()
        self._out_buf.clear()
        self._mon_buf.clear()
        deferred = False
        if release_cache and _MODEL_LOCK.acquire(blocking=False):
            try:
                _release_gpu_memory()
            finally:
                _MODEL_LOCK.release()
        elif release_cache:
            # A cancelled load can outlive the short join timeout. Do not clear
            # workspaces during inference or delay the audio stop acknowledgement.
            deferred = True
            self._cleanup_ticket = object()
        if emit_state:
            self.stream_event(
                {
                    "type": "state",
                    "running": False,
                    "rvc_ready": False,
                    "stopped_ack": request_id is not None,
                    "model_vram_mb": _read_model_vram_mb(),
                    "message": "音频引擎已停止",
                }
            )
        if deferred:
            threading.Thread(
                target=self._finish_cleanup, args=(self._cleanup_ticket, emit_state),
                name="easy-rvc-gpu-cleanup", daemon=True,
            ).start()

    def _finish_cleanup(self, ticket, emit_state):
        with _MODEL_LOCK:
            if self._cleanup_ticket is not ticket:
                return
            _release_gpu_memory()
            with self._state_lock:
                if self._cleanup_ticket is ticket:
                    self._cleanup_ticket = None
                    if emit_state and not self.running:
                        self.stream_event({"type": "metrics", "model_vram_mb": _read_model_vram_mb()})


def detect_hardware() -> dict:
    # Actual adapter information is provided by the Rust DXGI monitor.
    return {"torch_available": True, "device": "auto", "gpu_name": None}


def _verify_gpu_torch(backend: str):
    """Verify GPU-accelerated PyTorch + conv1d kernel execution for the requested backend."""
    import torch

    gpu_available = torch.cuda.is_available()
    cuda_build = getattr(torch.version, "cuda", None)
    rocm_build = getattr(torch.version, "hip", None)
    if not gpu_available:
        raise RuntimeError(
            "PyTorch cannot access a supported GPU. Please check your NVIDIA or AMD GPU driver."
        )
    if backend == "cuda" and (not cuda_build or rocm_build):
        raise RuntimeError("The installed PyTorch is not an NVIDIA CUDA build.")
    if backend == "rocm" and not rocm_build:
        raise RuntimeError("The installed PyTorch is not an AMD ROCm build.")

    device = "cuda"
    signal = torch.ones((1, 1, 32), device=device)
    kernel = torch.ones((1, 1, 3), device=device)
    result = torch.nn.functional.conv1d(signal, kernel).mean().item()
    if not math.isclose(result, 3.0, rel_tol=1e-5):
        raise RuntimeError(f"Inference self-test returned an unexpected result: {result}")
    detected_backend = "rocm" if rocm_build else "cuda"
    name = torch.cuda.get_device_name(0)
    return torch, detected_backend, name


def check_runtime(backend: str) -> None:
    """Exercise the installed inference and audio dependencies without opening a stream."""
    import sounddevice as sd
    import torchaudio  # noqa: F401
    import torchfcpe  # noqa: F401

    sd.query_hostapis()
    _ensure_ml_imports()
    torch, _, name = _verify_gpu_torch(backend)
    print(f"Runtime fingerprint: {_probe_fingerprint or ''}", file=_REAL_STDOUT, flush=True)
    print(f"Runtime verified: PyTorch {torch.__version__} · {name}", file=_REAL_STDOUT, flush=True)


def main() -> None:
    engine = RealtimeAudioEngine()
    hw = detect_hardware()
    emit({"type": "ready", "pid": os.getpid(), **hw})

    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
            cmd = msg.get("cmd")
            if cmd == "ping":
                emit({"type": "pong"})
            elif cmd == "start":
                try:
                    engine.start(msg)
                except Exception as err:
                    engine.stop()
                    engine.stream_event({"type": "error", "message": str(err)})
            elif cmd == "rebind_audio":
                engine.rebind_audio(msg)
            elif cmd == "update":
                engine.update(msg)
            elif cmd == "stop":
                engine.stop(
                    msg.get("request_id"),
                    release_cache=not bool(msg.get("keep_cache", False)),
                )
            elif cmd in ("play_sfx", "play_app_audio"):
                playback_id = msg.get("sfx_playback_id")
                try:
                    if cmd == "play_app_audio":
                        name = msg["name"]
                        engine.play_app_audio(msg["helper"], int(msg["pid"]), name, playback_id)
                        path = name
                    else:
                        path = msg["path"]
                        name = engine.play_sfx(
                            path, playback_id,
                            local_only=bool(msg.get("local_only", False)),
                            monitor=msg.get("monitor"),
                            clip_gain=float(msg.get("clip_gain", 1.0)),
                        )
                    engine.stream_event({
                        "type": "sfx_started", "name": name, "path": path,
                        "sfx_playback_id": playback_id,
                    })
                except Exception as err:
                    engine.stream_event({
                        "type": "sfx_failed", "message": str(err), "sfx_playback_id": playback_id,
                    })
            elif cmd == "stop_sfx":
                engine.soundpad.stop(fade=True)
                engine.stream_event({"type": "sfx_stopped", "sfx_playback_id": msg.get("sfx_playback_id")})
            elif cmd == "quit":
                break
            else:
                emit({"type": "error", "message": f"Unknown command: {cmd}"})
        except Exception as err:
            emit(
                {
                    "type": "error",
                    "message": str(err),
                    "traceback": traceback.format_exc(),
                }
            )
    engine.stop()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--check-runtime":
        check_runtime(sys.argv[2])
        _safe_process_exit(0)
    else:
        main()
        _safe_process_exit(0)
