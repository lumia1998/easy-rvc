import math
import os
import threading
import types
from concurrent.futures import ThreadPoolExecutor

import numpy as np
import torch
import torch.nn.functional as F
import torch.nn.utils.parametrize
from torch import Tensor

from rvc.configs.config import inference_config
from rvc.lib.algorithm.synthesizers import Synthesizer
from rvc.lib.predictors.f0 import FCPE, RMVPE
from rvc.lib.utils import HubertModelWithFinalProj, load_embedding
from rvc.realtime.precision import (
    configure_rocm_fast_backend,
    enable_experimental_tf32,
    realtime_model_dtype,
)
from rvc.realtime.utils.fcpe import RealtimeMel, local_decoder
from rvc.realtime.utils.torch import AudioProcessorTorch, IndexWrapper

# In-process caches keep shared HuBERT & F0 models hot across rapid voice model switches.
# Explicitly cleared via clear_runtime_caches() when the user stops voice changing.
_CACHE_LOCK = threading.Lock()
_HUBERT_CACHE: dict[tuple, torch.nn.Module] = {}
_F0_CACHE: dict[tuple, object] = {}
_WARMUP_STREAMS = {}


def graph_warmup_stream(device):
    # BLAS allocates a workspace per stream. Model work is serialized by the engine.
    with _CACHE_LOCK:
        if device not in _WARMUP_STREAMS:
            _WARMUP_STREAMS[device] = torch.cuda.Stream(device=device)
        return _WARMUP_STREAMS[device]


def clear_runtime_caches() -> None:
    """Release cached shared HuBERT and F0 models to return GPU VRAM when idle."""
    with _CACHE_LOCK:
        _HUBERT_CACHE.clear()
        _F0_CACHE.clear()
        _WARMUP_STREAMS.clear()


class RealtimeVoiceConverter:
    """Performs realtime voice conversion using an RVC Synthesizer."""

    def __init__(self, weight_root, device=None):
        self.config = inference_config()
        if device is not None:
            self.config.device = device
        enable_experimental_tf32(self.config.device, self.config.gpu_name)
        configure_rocm_fast_backend(self.config.device)
        self.tgt_sr = None
        self.net_g = None
        self.cpt = None
        self.version = None
        self.use_f0 = None
        self.dtype = realtime_model_dtype(self.config.device)
        self.load_model(weight_root)
        self.setup_network()

    def load_model(self, weight_root):
        self.model_path = weight_root
        if not weight_root or not os.path.isfile(weight_root):
            raise FileNotFoundError(f"Voice model not found: {weight_root}")
        if not weight_root.lower().endswith(".pth"):
            raise ValueError(f"Unsupported voice model file: {weight_root}")
        try:
            self.cpt = torch.load(weight_root, map_location="cpu", weights_only=True, mmap=True)
        except (TypeError, RuntimeError):
            self.cpt = torch.load(weight_root, map_location="cpu", weights_only=True)

    def setup_network(self):
        if self.cpt is None:
            return
        model_config = list(self.cpt["config"])
        self.tgt_sr = model_config[-1]
        model_config[-3] = self.cpt["weight"]["emb_g.weight"].shape[0]
        self.use_f0 = self.cpt.get("f0", 1)

        self.version = self.cpt.get("version", "v1")
        self.text_enc_hidden_dim = 768 if self.version == "v2" else 256
        self.vocoder = self.cpt.get("vocoder", "HiFi-GAN")
        self.net_g = Synthesizer(
            *model_config,
            use_f0=self.use_f0,
            text_enc_hidden_dim=self.text_enc_hidden_dim,
            vocoder=self.vocoder,
        )

        self.net_g.load_state_dict(self.cpt["weight"], strict=False)
        strip_parametrizations(self.net_g)
        for attn in self.net_g.enc_p.encoder.attn_layers:
            attn.fuse_qkv()
        self.cpt = None
        self.net_g.to(device=self.config.device, dtype=self.dtype).eval()
        # Keep the waveform vocoder (including NSF harmonic phase synthesis) in FP32
        # by default so 10-bit FP16 mantissa rounding never injects high-frequency hiss.
        if self.dtype == torch.float16:
            if os.environ.get("EASY_RVC_FP16_DECODER") == "1":
                if hasattr(self.net_g.dec, "m_source"):
                    self.net_g.dec.m_source.float()
                print(f"Synthesizer weights: {self.dtype} (FP16 vocoder).", flush=True)
            else:
                self.net_g.dec.float()
                print(f"Synthesizer weights: {self.dtype} (FP32 vocoder).", flush=True)
        else:
            print(f"Synthesizer weights: {self.dtype}.", flush=True)

    def inference(
        self,
        feats: Tensor,
        p_len: Tensor,
        sid: Tensor,
        pitch: Tensor,
        pitchf: Tensor,
        rate: Tensor = None,
        skip_head: int = None,
    ):
        output = self.net_g.infer(
            feats,
            p_len,
            pitch,
            pitchf,
            sid,
            rate,
            skip_head,
            unpadded=True,
        )[0][0, 0]
        return torch.clip(output, -1.0, 1.0, out=output)


class Realtime_Pipeline:
    def __init__(
        self,
        vc: RealtimeVoiceConverter,
        hubert_model: HubertModelWithFinalProj = None,
        index=None,
        f0_method: str = "fcpe",
        sid: int = 0,
        cancel_event=None,
    ):
        self.vc = vc
        self.hubert_model = hubert_model
        self.embedder_dtype = next(self.hubert_model.parameters()).dtype
        self.index = index
        self.use_f0 = vc.use_f0
        self.version = vc.version
        # Official RVC v1 models consume HuBERT layer 9 + final_proj (256-dim); v2 consumes layer 12 (768-dim).
        self._hubert_output_layer = 9 if self.version == "v1" else None
        self._hubert_supports_layer = bool(
            getattr(self.hubert_model, "supports_output_layer", False)
        )
        self.f0_method = f0_method
        self.sample_rate = 16000
        self.tgt_sr = vc.tgt_sr
        self.window = 160
        self.f0_min = 50.0
        self.f0_max = 1100.0
        self.f0_mel_min = 1127.0 * math.log1p(self.f0_min / 700.0)
        self.f0_mel_max = 1127.0 * math.log1p(self.f0_max / 700.0)
        self.device = vc.config.device
        self.sid = sid
        self.torch_sid = torch.tensor([sid], device=self.device, dtype=torch.int64)
        self.f0_model = self.setup_f0(self.f0_method, cancel_event=cancel_event)
        self.dtype = vc.dtype
        # Reusable GPU scalar tensors keep pitch changes and p_len graph-safe with zero recapture.
        self._p_len_tensor = torch.zeros(1, device=self.device, dtype=torch.int64)
        self._f0_scale = torch.ones(1, device=self.device, dtype=torch.float32)
        self._index_weight = torch.zeros(1, device=self.device, dtype=self.dtype)
        self._index_rate = 0.0
        self.index_generation = 0
        self._graph_cache = None
        self._graph_failed = False

        gpu_name = (vc.config.gpu_name or "").upper()
        is_hip = getattr(torch.version, "hip", None) is not None
        is_rdna4 = False
        if str(self.device).startswith("cuda") and torch.cuda.is_available():
            props = torch.cuda.get_device_properties(self.device)
            is_rdna4 = getattr(props, "gcnArchName", "").startswith("gfx120")
        is_nvidia_cuda = "NVIDIA" in gpu_name and not is_hip and "ZLUDA" not in gpu_name
        is_amd_rdna4_hip = is_hip and is_rdna4
        graphs_disabled = (
            os.environ.get("EASY_RVC_DISABLE_GRAPHS") == "1"
            or os.environ.get("APPLIO_DISABLE_CUDA_GRAPHS") == "1"
        )
        self._graph_supported = (
            isinstance(vc.net_g, torch.nn.Module)
            and str(self.device).startswith("cuda")
            and (is_nvidia_cuda or is_amd_rdna4_hip)
            and not graphs_disabled
        )
        self._new_graph_pool()

    def _new_graph_pool(self):
        self._graph_pool = None
        if self._graph_supported:
            try:
                self._graph_pool = torch.cuda.graph_pool_handle()
            except (RuntimeError, AttributeError) as exc:
                self._graph_supported = False
                print(f"[!] Graph pool unavailable; using eager inference: {exc}", flush=True)

    def setup_f0(self, f0_method: str = "fcpe", cancel_event=None):
        if not self.use_f0:
            return None
        model_dtype = realtime_model_dtype(self.device)
        cache_key = (f0_method, str(self.device), model_dtype)
        with _CACHE_LOCK:
            cached = _F0_CACHE.get(cache_key)
        if cached is not None:
            return cached
        if f0_method == "rmvpe":
            model = RMVPE(
                device=self.device,
                sample_rate=self.sample_rate,
                hop_size=self.window,
                model_dtype=model_dtype,
            )
            with _CACHE_LOCK:
                if cancel_event is not None and cancel_event.is_set():
                    raise InterruptedError("已取消模型加载")
                _F0_CACHE[cache_key] = model
            return model
        if f0_method == "fcpe":
            f0_model = FCPE(
                device=self.device,
                sample_rate=self.sample_rate,
                hop_size=self.window,
            )
            if self.device != "mps":
                f0_model.model.wav2mel.mel_extractor = RealtimeMel(
                    f0_model.model.wav2mel.mel_extractor
                )
            f0_model.model.model.latent2cents_local_decoder = types.MethodType(
                local_decoder, f0_model.model.model
            )
            strip_parametrizations(f0_model.model)
            with _CACHE_LOCK:
                if cancel_event is not None and cancel_event.is_set():
                    raise InterruptedError("已取消模型加载")
                _F0_CACHE[cache_key] = f0_model
            return f0_model
        raise ValueError(f"Unsupported pitch predictor: {f0_method}")

    def get_f0(self, x: Tensor):
        """Estimate F0 on-device using the pre-updated self._f0_scale multiplier."""
        if self.f0_method == "rmvpe":
            f0 = self.f0_model.get_f0(x, filter_radius=0.03)
        elif self.f0_method == "fcpe":
            f0 = self.f0_model.model.infer(
                x.float().to(self.device).unsqueeze(0),
                sr=self.f0_model.sample_rate,
                decoder_mode="local_argmax",
                threshold=0.006,
            ).squeeze()
        else:
            raise ValueError(f"Unsupported pitch predictor: {self.f0_method}")

        f0 = torch.as_tensor(f0, dtype=torch.float32, device=self.device).reshape(-1)
        f0 = f0 * self._f0_scale

        # Quantize f0 into 255 mel buckets for coarse pitch embedding.
        f0_mel = 1127.0 * torch.log1p(f0 / 700.0)
        f0_mel = torch.clip(
            (f0_mel - self.f0_mel_min) * 254 / (self.f0_mel_max - self.f0_mel_min) + 1,
            1,
            255,
            out=f0_mel,
        )
        f0_coarse = torch.round(f0_mel, out=f0_mel).long()
        return f0_coarse, f0

    def _voice_conversion(
        self,
        audio: Tensor,
        pitch: Tensor,
        pitchf: Tensor,
        *,
        p_len: int,
        skip_head: int,
        return_length: int,
        block_size_16k: int,
        index_rate: float = 0.5,
        protect: float = 0.5,
        volume_envelope: float = 1,
    ):
        with torch.no_grad():
            assert audio.dim() == 1, audio.dim()
            if self.use_f0:
                shift = block_size_16k // self.window
                f0_frame = block_size_16k + 800
                if self.f0_method == "rmvpe":
                    f0_frame = 5120 * ((f0_frame - 1) // 5120 + 1) - 160
                elif self.f0_method == "fcpe":
                    f0_frame = max(f0_frame, 4800)
                f0_frame = min(f0_frame, audio.shape[0])

                f0_coarse_new, f0_new = self.get_f0(audio[-f0_frame:])
                if shift > 0:
                    pitch[:-shift] = pitch[shift:].clone()
                    pitchf[:-shift] = pitchf[shift:].clone()
                interior_coarse = (
                    f0_coarse_new[3:-1]
                    if f0_coarse_new.shape[0] > 4
                    else f0_coarse_new
                )
                interior_f = f0_new[3:-1] if f0_new.shape[0] > 4 else f0_new
                pitch[-interior_coarse.shape[0] :] = interior_coarse
                pitchf[-interior_f.shape[0] :] = interior_f
            else:
                pitch, pitchf = None, None

            model_input = audio.unsqueeze(0).to(dtype=self.embedder_dtype)
            if self._hubert_output_layer is not None and self._hubert_supports_layer:
                feats = self.hubert_model(
                    model_input, output_layer=self._hubert_output_layer
                ).last_hidden_state
            else:
                feats = self.hubert_model(model_input).last_hidden_state
            use_index = self.index.loaded and index_rate > 0
            raw_index = (
                self.version == "v1"
                and use_index
                and self.index.d != self.vc.text_enc_hidden_dim
            )
            if self.version == "v1" and not raw_index:
                project = self.hubert_model.final_proj
                feats = project(feats.to(dtype=project.weight.dtype))
            feats = feats.to(self.dtype)

            feats = torch.cat((feats, feats[:, -1:, :]), 1)
            feats0 = None
            if use_index:
                skip_offset = skip_head // 2
                queries = feats[0, skip_offset:]
                retrieved = self.index.retrieve(queries)
                if retrieved is not None:
                    if self.use_f0 and protect < 0.5:
                        feats0 = feats.clone()
                    queries.lerp_(retrieved, self._index_weight)

            if raw_index:
                project = self.hubert_model.final_proj
                proj_dtype = project.weight.dtype
                feats = project(feats.to(proj_dtype)).to(self.dtype)
                if feats0 is not None:
                    feats0 = project(feats0.to(proj_dtype)).to(self.dtype)

            feats = F.interpolate(feats.permute(0, 2, 1), scale_factor=2).permute(
                0, 2, 1
            )[:, :p_len, :]

            if self.use_f0:
                pitch_p = pitch[-p_len:].unsqueeze(0)
                pitchf_p = pitchf[-p_len:].unsqueeze(0)
                if feats0 is not None:
                    feats0 = F.interpolate(
                        feats0.permute(0, 2, 1), scale_factor=2
                    ).permute(0, 2, 1)[:, :p_len, :]
                    blend = (
                        torch.where(pitchf_p < 1, protect, 1.0)
                        .to(dtype=feats.dtype)
                        .unsqueeze(-1)
                    )
                    feats = torch.lerp(feats0, feats, blend)
            else:
                pitch_p, pitchf_p = None, None

            head = max(0, min(feats.shape[1] - 1, feats.shape[1] - return_length))
            # Pass a short slice of already-computed left context into flow+dec so
            # the crossfade head never starts on zero-padded dilated-conv edges.
            dec_pad = min(head, 6)
            self._p_len_tensor.fill_(p_len)
            out_audio = self.vc.inference(
                feats,
                self._p_len_tensor,
                self.torch_sid,
                pitch_p,
                pitchf_p,
                None,
                head - dec_pad,
            )
            if dec_pad > 0:
                trim = dec_pad * (int(self.tgt_sr) // 100)
                if out_audio.shape[0] > trim:
                    out_audio = out_audio[trim:]
            return self._finish_audio(out_audio, audio, return_length, volume_envelope)

    def _finish_audio(self, out_audio, audio, return_length, volume_envelope):
        with torch.no_grad():
            out_audio = out_audio.float()
            if volume_envelope < 1:
                rms_src = audio[-(return_length * self.window) :]
                out_audio = AudioProcessorTorch.change_rms(
                    rms_src,
                    self.sample_rate,
                    out_audio,
                    self.tgt_sr,
                    volume_envelope,
                    device=self.device,
                    dtype=torch.float32,
                )
        return out_audio

    def prepare_index(self, index_rate, before_release=None):
        """Change weights in place; index storage changes own a new graph pool."""
        if index_rate != self._index_rate:
            self._index_weight.fill_(index_rate)
            self._index_rate = index_rate
        enabled = index_rate > 0
        if enabled == self.index.load_attempted:
            return

        # A HIP private pool handle cannot be reused after the last graph
        # relinquishes it. Drain outstanding replays before freeing the index.
        self._release_graphs(before_release)
        self.index_generation += 1
        if enabled:
            self.index.load(device=self.device, dtype=self.dtype)
        else:
            self.index.unload()
        self._new_graph_pool()

    def voice_conversion(self, audio, pitch, pitchf, f0_up_key=0, **options):
        self._f0_scale.fill_(2.0 ** (f0_up_key / 12.0))
        index_rate = options.get("index_rate", 0.5)
        self.prepare_index(index_rate)
        # Only CPU FAISS retrieval must run outside CUDA/HIP graph capture;
        # GPU-resident index retrieval stays inside the captured graph.
        if (
            not self._graph_supported
            or self._graph_failed
            or (index_rate > 0 and self.index.loaded and not self.index.is_gpu)
            or self.f0_method not in ("fcpe", "rmvpe")
        ):
            self._graph_cache = None
            return self._voice_conversion(audio, pitch, pitchf, **options)

        # Both pitch and retrieval strength are live device tensors.
        key = (
            audio.data_ptr(),
            pitch.data_ptr() if pitch is not None else None,
            pitchf.data_ptr() if pitchf is not None else None,
            tuple(sorted((k, v) for k, v in options.items() if k != "index_rate")),
            self.index_generation,
            id(self.vc.net_g),
            id(self.hubert_model),
            id(self.f0_model),
            id(self.torch_sid),
            self.dtype,
            self.embedder_dtype,
            torch.backends.cuda.matmul.allow_tf32,
            torch.backends.cudnn.allow_tf32,
            torch.backends.cudnn.benchmark,
        )
        if self._graph_cache is None or self._graph_cache[0] != key:
            if self._graph_cache is not None:
                self._release_graphs()
                self._new_graph_pool()
                if not self._graph_supported:
                    return self._voice_conversion(audio, pitch, pitchf, **options)
            saved_pitch = pitch.clone() if pitch is not None else None
            saved_pitchf = pitchf.clone() if pitchf is not None else None
            original_stream = torch.cuda.current_stream(self.device)
            warmup_stream = None
            try:
                warmup_stream = graph_warmup_stream(self.device)
                warmup_stream.wait_stream(original_stream)
                with torch.cuda.stream(warmup_stream):
                    for _ in range(2):
                        self._voice_conversion(audio, pitch, pitchf, **options)
                original_stream.wait_stream(warmup_stream)
                graph = torch.cuda.CUDAGraph()
                with torch.cuda.graph(graph, pool=self._graph_pool):
                    output = self._voice_conversion(audio, pitch, pitchf, **options)
                self._graph_cache = (key, graph, output)
                torch.cuda.empty_cache()
            except (RuntimeError, torch.OutOfMemoryError) as error:
                print(
                    f"[!] Warning: CUDA/HIP graph capture failed ({error}); "
                    "falling back to eager inference.",
                    flush=True,
                )
                self._graph_failed = True
                self._graph_cache = None
            finally:
                if warmup_stream is not None:
                    original_stream.wait_stream(warmup_stream)
                torch.cuda.set_stream(original_stream)
                if saved_pitch is not None:
                    pitch.copy_(saved_pitch)
                    pitchf.copy_(saved_pitchf)
            if self._graph_failed:
                return self._voice_conversion(audio, pitch, pitchf, **options)

        self._graph_cache[1].replay()
        return self._graph_cache[2]

    def _release_graphs(self, before_release=None):
        if self._graph_supported:
            torch.cuda.synchronize(self.device)
        if before_release is not None:
            before_release()
        cache = self._graph_cache
        self._graph_cache = None
        if cache is not None:
            graph = cache[1]
            if hasattr(graph, "reset"):
                try:
                    graph.reset()
                except Exception:
                    pass
        self._graph_pool = None

    def close(self, before_release=None) -> None:
        self._release_graphs(before_release)
        if self.index is not None:
            self.index.unload()


def create_pipeline(
    model_path: str = None,
    index_path: str = None,
    f0_method: str = "fcpe",
    embedder_model: str = None,
    embedder_model_custom: str = None,
    sid: int = 0,
    device: str = None,
    progress_cb=None,
    cancel_event=None,
):
    """Initialize real-time voice conversion pipeline."""

    def _step(msg: str):
        if cancel_event is not None and cancel_event.is_set():
            raise InterruptedError("已取消模型加载")
        if progress_cb is not None:
            progress_cb(msg)

    embedder_model = embedder_model or "contentvec"
    cfg = inference_config()
    target_device = device if device is not None else cfg.device
    configure_rocm_fast_backend(target_device)
    dtype = realtime_model_dtype(target_device)

    def _warm_gpu_blas():
        if not str(target_device).startswith("cuda") or not torch.cuda.is_available():
            return
        try:
            with torch.no_grad():
                a32 = torch.zeros((32, 32), device=target_device, dtype=torch.float32)
                _ = a32 @ a32
                if dtype == torch.float16:
                    a16 = torch.zeros((32, 32), device=target_device, dtype=torch.float16)
                    _ = a16 @ a16
        except Exception:
            pass

    # Weight-only INT8 dequantizes to FP16 on every call (both slower and noisier
    # than pure FP16 Fused-QKV), so keep it opt-in for tight-VRAM setups.
    use_int8_hubert = (
        dtype in (torch.float16, torch.bfloat16)
        and os.environ.get("EASY_RVC_INT8_HUBERT") == "1"
        and os.environ.get("EASY_RVC_DISABLE_INT8_HUBERT") != "1"
    )
    hubert_key = (embedder_model, embedder_model_custom, str(target_device), dtype, use_int8_hubert)
    with _CACHE_LOCK:
        cached_hubert = _HUBERT_CACHE.get(hubert_key)

    if cached_hubert is not None:
        _step("正在读取模型权重与构建合成网络...")
        vc = RealtimeVoiceConverter(model_path, device=device)
        hubert_model = cached_hubert
    else:
        _step(f"正在并行加载合成网络与语音编码器 ({embedder_model})...")
        with ThreadPoolExecutor(max_workers=3) as pool:
            blas_future = pool.submit(_warm_gpu_blas)
            hubert_future = pool.submit(
                load_embedding,
                embedder_model,
                embedder_model_custom,
                progress_cb=progress_cb,
                cancel_event=cancel_event,
            )
            vc = RealtimeVoiceConverter(model_path, device=device)
            hubert_model = hubert_future.result()
            blas_future.result()
        _step("正在优化语音编码器并移至计算设备...")
        strip_parametrizations(hubert_model)
        if isinstance(hubert_model, HubertModelWithFinalProj):
            if use_int8_hubert:
                hubert_model.quantize_int8(dtype)
            else:
                hubert_model.fuse_qkv()
        if cancel_event is not None and cancel_event.is_set():
            raise InterruptedError("已取消模型加载")
        hubert_model.to(device=vc.config.device, dtype=dtype).eval()
        if dtype == torch.float16 and isinstance(hubert_model, HubertModelWithFinalProj):
            hubert_model.keep_frontend_fp32()
        with _CACHE_LOCK:
            if cancel_event is not None and cancel_event.is_set():
                raise InterruptedError("已取消模型加载")
            _HUBERT_CACHE[hubert_key] = hubert_model
        if use_int8_hubert:
            mode_tag = "FP32-Frontend + INT8 Fused-QKV" if dtype == torch.float16 else "INT8 Fused-QKV"
        else:
            mode_tag = "FP32-Frontend + Fused-QKV" if dtype == torch.float16 else "Fused-QKV"
        print(f"HuBERT weights: {dtype} ({mode_tag}).", flush=True)

    # Enforce exact feature-dimension match (256 for RVC v1, 768 for RVC v2) so a mismatched
    # v2 768-dim layer-12 .index never corrupts a v1 layer-9 model.
    dimensions = (vc.text_enc_hidden_dim,)
    index = IndexWrapper(index_path, dimensions)

    _step(f"正在准备音高提取模型 ({str(f0_method).upper()})...")
    return Realtime_Pipeline(
        vc,
        hubert_model,
        index,
        f0_method,
        sid,
        cancel_event=cancel_event,
    )


def strip_parametrizations(module: torch.nn.Module):
    """Remove all parametrizations (e.g., weight norm) from a module."""
    for _, submodule in module.named_modules():
        if hasattr(submodule, "weight_g") and hasattr(submodule, "weight_v"):
            torch.nn.utils.remove_weight_norm(submodule)
        if hasattr(submodule, "parametrizations"):
            for pname in list(submodule.parametrizations.keys()):
                torch.nn.utils.parametrize.remove_parametrizations(
                    submodule, pname, leave_parametrized=True
                )
