import math
import os
import sys

if sys.platform == "darwin":
    os.environ.setdefault("PYTORCH_ENABLE_MPS_FALLBACK", "1")
import numpy as np
import torch
import torch.nn.functional as F
import torchaudio.transforms as tat

from rvc.realtime.pipeline import create_pipeline, graph_warmup_stream
from rvc.realtime.utils.torch import circular_write

SAMPLE_RATE = 16000
AUDIO_SAMPLE_RATE = 48000


def phase_vocoder(
    a,
    b,
    fade_out,
    fade_in,
    *,
    window=None,
    fade_out_sq=None,
    fade_in_sq=None,
    inv_orders=None,
    time_pows=None,
    dft_tables=None,
):
    """Crossfade overlap samples using phase-aligned sinusoidal synthesis."""
    if a.device.type == "mps":
        return phase_vocoder(a.cpu(), b.cpu(), fade_out.cpu(), fade_in.cpu()).to(
            a.device
        )

    if window is None:
        window = (fade_out * fade_in).sqrt()
    n = a.shape[0]
    if dft_tables is not None:
        rfft_cos, rfft_sin, irfft_cos, irfft_sin, orders_f, inv_fact = dft_tables
        aw = a * window
        bw = b * window
        fa_re = aw @ rfft_cos
        fa_im = aw @ rfft_sin
        fb_re = bw @ rfft_cos
        fb_im = bw @ rfft_sin
        phia = torch.atan2(fa_im, fa_re)
        delta = torch.atan2(fb_im, fb_re) - phia
        delta -= 2 * torch.pi * (delta / (2 * torch.pi) + 0.5).floor()
        mag = torch.hypot(fa_re, fa_im) + torch.hypot(fb_re, fb_im)
        ang_mid = phia + delta * 0.5
        d_pows = delta[None, :].pow(orders_f) * inv_fact
        phase_k = ang_mid[None, :] + orders_f * (0.5 * torch.pi)
        amp_k = mag[None, :] * d_pows
        terms = (amp_k * torch.cos(phase_k)) @ irfft_cos + (
            amp_k * torch.sin(phase_k)
        ) @ irfft_sin
        overlap = (terms * time_pows).sum(0)
        fo_sq = fade_out_sq if fade_out_sq is not None else fade_out.square()
        fi_sq = fade_in_sq if fade_in_sq is not None else fade_in.square()
        return a * fo_sq + b * fi_sq + overlap * window

    fa = torch.fft.rfft(a * window)
    fb = torch.fft.rfft(b * window)
    phia = fa.angle()
    delta = fb.angle() - phia
    delta -= 2 * torch.pi * (delta / (2 * torch.pi) + 0.5).floor()

    # Center the phase interpolation at the midpoint. The residual rotation
    # is at most pi/2, so 13 Taylor terms give an error below 6e-8 before
    # roundoff. Each term is a regular inverse FFT over the original bins.
    spectrum = torch.polar(fa.abs() + fb.abs(), phia + delta * 0.5)
    rotation = torch.complex(torch.zeros_like(delta), delta)
    if inv_orders is None or time_pows is None:
        orders = torch.arange(13, device=a.device)[:, None]
        inv_orders = 1.0 / orders[1:]
        time = torch.arange(n, device=a.device, dtype=a.dtype) / n - 0.5
        time_pows = time.pow(orders)
    factors = torch.cat((spectrum[None, :], rotation * inv_orders), dim=0)
    terms = torch.fft.irfft(factors.cumprod(dim=0), n=n)
    overlap = (terms * time_pows).sum(0)
    fo_sq = fade_out_sq if fade_out_sq is not None else fade_out.square()
    fi_sq = fade_in_sq if fade_in_sq is not None else fade_in.square()
    return a * fo_sq + b * fi_sq + overlap * window


class Realtime:
    def __init__(
        self,
        model_path: str = None,
        index_path: str = None,
        f0_method: str = "fcpe",
        embedder_model: str = None,
        embedder_model_custom: str = None,
        silent_threshold: int = -90,
        sid: int = 0,
        **kwargs,
    ):
        self.sample_rate = SAMPLE_RATE
        self.convert_buffer = None
        self.pitch_buffer = None
        self.pitchf_buffer = None
        self.return_length = 0
        self.skip_head = 0
        self.input_sensitivity = 10 ** (silent_threshold / 20)
        self.window_size = self.sample_rate // 100
        self.model_path = model_path
        self.index_path = index_path
        self.embedder_model = embedder_model
        self.embedder_model_custom = embedder_model_custom

        self.pipeline = create_pipeline(
            model_path,
            index_path,
            f0_method,
            embedder_model,
            embedder_model_custom,
            sid,
            device=kwargs.get("device"),
            progress_cb=kwargs.get("progress_cb"),
            cancel_event=kwargs.get("cancel_event"),
        )
        self.device = self.pipeline.device
        self.dtype = self.pipeline.dtype
        self.resample_in = tat.Resample(
            orig_freq=AUDIO_SAMPLE_RATE, new_freq=self.sample_rate, dtype=torch.float32
        ).to(self.device)
        if self.pipeline.tgt_sr == AUDIO_SAMPLE_RATE:
            self.resample_out = None
            self._resample_pad_in = 0
            self._resample_pad_out = 0
        else:
            # High-quality 16-lobe sinc filter + exact integer reflect padding eliminates
            # high-frequency aliasing and block-boundary dips on 32k/40k -> 48k upsampling.
            self.resample_out = tat.Resample(
                orig_freq=self.pipeline.tgt_sr,
                new_freq=AUDIO_SAMPLE_RATE,
                lowpass_filter_width=16,
                rolloff=0.945,
                dtype=torch.float32,
            ).to(self.device)
            gcd_sr = math.gcd(int(self.pipeline.tgt_sr), AUDIO_SAMPLE_RATE)
            step_in = int(self.pipeline.tgt_sr) // gcd_sr
            step_out = AUDIO_SAMPLE_RATE // gcd_sr
            mult = max(1, (64 + step_in - 1) // step_in)
            self._resample_pad_in = step_in * mult
            self._resample_pad_out = step_out * mult

    def resample_to_output(self, audio_model: torch.Tensor) -> torch.Tensor:
        audio_f32 = audio_model.float()
        if self.resample_out is None:
            return audio_f32
        pad_in = self._resample_pad_in
        pad_out = self._resample_pad_out
        if pad_in > 0 and audio_f32.shape[0] > pad_in:
            padded = F.pad(audio_f32.unsqueeze(0), (pad_in, pad_in), mode="reflect").squeeze(0)
            resampled = self.resample_out(padded)
            return resampled[pad_out : resampled.shape[0] - pad_out]
        return self.resample_out(audio_f32)

    def realloc(
        self,
        block_frame: int,
        extra_frame: int,
        crossfade_frame: int,
        sola_search_frame: int,
    ):
        block_frame_16k = int(block_frame / AUDIO_SAMPLE_RATE * self.sample_rate)
        crossfade_frame_16k = int(crossfade_frame / AUDIO_SAMPLE_RATE * self.sample_rate)
        sola_search_frame_16k = int(
            sola_search_frame / AUDIO_SAMPLE_RATE * self.sample_rate
        )
        extra_frame_16k = int(extra_frame / AUDIO_SAMPLE_RATE * self.sample_rate)

        convert_size_16k = (
            block_frame_16k
            + sola_search_frame_16k
            + extra_frame_16k
            + crossfade_frame_16k
        )
        if (modulo := convert_size_16k % self.window_size) != 0:
            convert_size_16k = convert_size_16k + (self.window_size - modulo)
        self.convert_feature_size_16k = convert_size_16k // self.window_size

        self.block_frame_16k = block_frame_16k
        self.skip_head = extra_frame_16k // self.window_size
        self.return_length = self.convert_feature_size_16k - self.skip_head
        # Keep 16 kHz audio and F0 buffers in FP32 for exact STFT, F0, and NSF phase accumulation.
        self.convert_buffer = torch.zeros(
            convert_size_16k, dtype=torch.float32, device=self.device
        )
        self.pitch_buffer = torch.zeros(
            self.convert_feature_size_16k + 1, dtype=torch.int64, device=self.device
        )
        self.pitchf_buffer = torch.zeros(
            self.convert_feature_size_16k + 1, dtype=torch.float32, device=self.device
        )
        # Pinned host DMA is fast on NVIDIA CUDA, but hurts latency on Windows AMD ROCm (HIP).
        is_nvidia_cuda = (
            str(self.device).startswith("cuda")
            and getattr(torch.version, "hip", None) is None
        )
        self._gpu_in_16k = torch.empty(
            block_frame_16k, dtype=torch.float32, device=self.device
        )
        self._pinned_in_16k = (
            torch.empty(block_frame_16k, dtype=torch.float32, pin_memory=True)
            if is_nvidia_cuda
            else None
        )

    def inference(
        self,
        audio_input: np.ndarray,
        f0_up_key: int = 0,
        index_rate: float = 0.5,
        protect: float = 0.5,
        volume_envelope: float = 1,
        audio_16k: np.ndarray = None,
    ):
        if self.pipeline is None:
            raise RuntimeError("Pipeline is not initialized.")

        if index_rate <= 0:
            self.pipeline.prepare_index(index_rate)

        if audio_16k is not None and audio_16k.shape[0] == self.block_frame_16k:
            if self._pinned_in_16k is not None:
                self._pinned_in_16k.copy_(torch.from_numpy(np.ascontiguousarray(audio_16k, dtype=np.float32)))
                self._gpu_in_16k.copy_(self._pinned_in_16k, non_blocking=True)
                audio_input_16k = self._gpu_in_16k
            else:
                audio_input_16k = torch.as_tensor(
                    audio_16k, dtype=torch.float32, device=self.device
                )
        else:
            audio_input_16k = self.resample_in(
                torch.as_tensor(audio_input, dtype=torch.float32, device=self.device)
            )

        if self.input_sensitivity > 1e-4:
            vol = max(torch.sqrt(torch.square(audio_input_16k).mean()).item(), 0.0)
            if vol < self.input_sensitivity:
                return None, vol
        else:
            vol = 1.0

        circular_write(audio_input_16k, self.convert_buffer)

        audio_model = self.pipeline.voice_conversion(
            self.convert_buffer,
            self.pitch_buffer,
            self.pitchf_buffer,
            f0_up_key=f0_up_key,
            index_rate=index_rate,
            p_len=self.convert_feature_size_16k,
            skip_head=self.skip_head,
            return_length=self.return_length,
            protect=protect,
            volume_envelope=volume_envelope,
            block_size_16k=self.block_frame_16k,
        )

        audio_out: torch.Tensor = self.resample_to_output(audio_model)
        return audio_out, vol


class VoiceChanger:
    def __init__(
        self,
        block_frame: int,
        cross_fade_overlap_size: float,
        extra_convert_size: float,
        model_path: str = None,
        index_path: str = None,
        f0_method: str = "fcpe",
        embedder_model: str = None,
        embedder_model_custom: str = None,
        silent_threshold: int = -90,
        sid: int = 0,
        **kwargs,
    ):
        self.block_frame = block_frame
        self.crossfade_frame = int(cross_fade_overlap_size * AUDIO_SAMPLE_RATE)
        self.extra_frame = int(extra_convert_size * AUDIO_SAMPLE_RATE)
        self.sola_search_frame = AUDIO_SAMPLE_RATE // 100
        self.sola_buffer = None
        self.vc_model = Realtime(
            model_path,
            index_path,
            f0_method,
            embedder_model,
            embedder_model_custom,
            silent_threshold,
            sid,
            **kwargs,
        )
        self.device = self.vc_model.device
        print(f"Realtime computation device: {self.device}.", flush=True)
        self.vc_model.realloc(
            self.block_frame,
            self.extra_frame,
            self.crossfade_frame,
            self.sola_search_frame,
        )
        self.generate_strength()

    def generate_strength(self):
        self.fade_in_window: torch.Tensor = (
            torch.sin(
                0.5
                * np.pi
                * torch.linspace(
                    0.0,
                    1.0,
                    steps=self.crossfade_frame,
                    device=self.device,
                    dtype=torch.float32,
                )
            )
            ** 2
        )

        self.fade_out_window: torch.Tensor = 1 - self.fade_in_window
        # Precompute phase vocoder & SOLA constants once to eliminate per-frame GPU allocations.
        self._pv_window = (self.fade_out_window * self.fade_in_window).sqrt()
        self._pv_fade_out_sq = self.fade_out_window.square()
        self._pv_fade_in_sq = self.fade_in_window.square()
        _orders = torch.arange(13, device=self.device)[:, None]
        self._pv_inv_orders = (1.0 / _orders[1:]).to(dtype=torch.float32)
        _time = (
            torch.arange(self.crossfade_frame, device=self.device, dtype=torch.float32)
            / self.crossfade_frame
            - 0.5
        )
        self._pv_time_pows = _time.pow(_orders)
        # On AMD ROCm/HIP, precompute exact real DFT/IDFT matrices for crossfade_frame
        # to bypass 1.2s+ rocFFT JIT compilation on cold start with identical audio output.
        is_hip = (
            str(self.device).startswith("cuda")
            and getattr(torch.version, "hip", None) is not None
        )
        if (
            is_hip
            and self.crossfade_frame <= 4096
            and os.environ.get("EASY_RVC_DISABLE_MATRIX_DFT") != "1"
        ):
            n_cf = int(self.crossfade_frame)
            n_bins = n_cf // 2 + 1
            k_f64 = torch.arange(n_bins, dtype=torch.float64)[:, None]
            n_f64 = torch.arange(n_cf, dtype=torch.float64)[None, :]
            ang = (2.0 * torch.pi / n_cf) * (k_f64 @ n_f64)
            rfft_cos = torch.cos(ang).T.to(device=self.device, dtype=torch.float32).contiguous()
            rfft_sin = (-torch.sin(ang)).T.to(device=self.device, dtype=torch.float32).contiguous()
            scale = torch.full((n_bins, 1), 2.0 / n_cf, dtype=torch.float64)
            scale[0, 0] = 1.0 / n_cf
            if n_cf % 2 == 0:
                scale[-1, 0] = 1.0 / n_cf
            irfft_cos = (torch.cos(ang) * scale).to(device=self.device, dtype=torch.float32).contiguous()
            irfft_sin = (-torch.sin(ang) * scale).to(device=self.device, dtype=torch.float32).contiguous()
            orders_f = torch.arange(13, device=self.device, dtype=torch.float32)[:, None]
            inv_fact = torch.ones(13, 1, dtype=torch.float64)
            for j in range(1, 13):
                inv_fact[j, 0] = inv_fact[j - 1, 0] / j
            inv_fact = inv_fact.to(device=self.device, dtype=torch.float32)
            self._pv_dft_tables = (
                rfft_cos,
                rfft_sin,
                irfft_cos,
                irfft_sin,
                orders_f,
                inv_fact,
            )
        else:
            self._pv_dft_tables = None
        self._sola_base_positions = torch.arange(
            self.block_frame + self.crossfade_frame, device=self.device
        )
        is_nvidia_cuda = (
            str(self.device).startswith("cuda")
            and getattr(torch.version, "hip", None) is None
        )
        self._pinned_out = (
            torch.empty(self.block_frame, dtype=torch.float32, pin_memory=True)
            if is_nvidia_cuda
            else None
        )
        self.sola_denominator_kernel = torch.ones(
            1, 1, self.crossfade_frame, device=self.device, dtype=torch.float32
        )
        self.sola_buffer = torch.zeros(
            self.crossfade_frame, device=self.device, dtype=torch.float32
        )
        self._sola_graph_cache = None
        self._sola_graph_failed = False
        self._unified_graph_cache = None
        self._unified_graph_failed = False
        self._tail_remaining = 0

    def _phase_aligned_output(self, audio, block_size):
        """SOLA and phase crossfade with the alignment offset kept on-device."""
        needed = block_size + self.crossfade_frame
        padded = F.pad(
            audio, (0, max(0, needed + self.sola_search_frame - audio.shape[0]))
        )
        conv_input = padded[
            None, None, : self.crossfade_frame + self.sola_search_frame
        ].float()
        numerator = F.conv1d(conv_input, self.sola_buffer[None, None, :])
        denominator = torch.sqrt(
            F.conv1d(conv_input**2, self.sola_denominator_kernel) + 1e-8
        )
        offset = torch.argmax(numerator[0, 0] / denominator[0, 0])
        if needed == self._sola_base_positions.shape[0]:
            positions = self._sola_base_positions + offset
        else:
            positions = torch.arange(needed, device=audio.device) + offset
        aligned = padded.index_select(0, positions)
        overlap_in = aligned[: self.crossfade_frame]
        pv_out = phase_vocoder(
            self.sola_buffer,
            overlap_in,
            self.fade_out_window,
            self.fade_in_window,
            window=self._pv_window,
            fade_out_sq=self._pv_fade_out_sq,
            fade_in_sq=self._pv_fade_in_sq,
            inv_orders=self._pv_inv_orders,
            time_pows=self._pv_time_pows,
            dft_tables=self._pv_dft_tables,
        )
        # On the first block after silence or reset, sola_buffer is all zeros;
        # phase-warping against zero energy chirps the onset attack. Select a
        # clean fade-in branchlessly so CUDA/HIP Graph capture stays valid.
        has_prev = self.sola_buffer.square().sum() > 1e-10
        aligned[: self.crossfade_frame] = torch.where(
            has_prev, pv_out, overlap_in * self.fade_in_window
        )
        self.sola_buffer.copy_(aligned[block_size:needed])
        return aligned[:block_size]

    def _graph_phase_output(self, audio, block_size):
        if self._sola_graph_failed:
            return self._phase_aligned_output(audio, block_size)
        pool = getattr(self.vc_model.pipeline, "_graph_pool", None)
        key = (tuple(audio.shape), audio.dtype, audio.device, block_size, id(pool))
        cache = self._sola_graph_cache
        if cache is None or cache[0] != key:
            if cache is not None:
                graph_old = cache[2]
                self._sola_graph_cache = None
                if hasattr(graph_old, "reset"):
                    try:
                        torch.cuda.synchronize(self.device)
                        graph_old.reset()
                    except Exception:
                        pass
            static_audio = torch.empty_like(audio)
            static_audio.copy_(audio)
            saved = self.sola_buffer.clone()
            original_stream = torch.cuda.current_stream(self.device)
            warmup_stream = None
            try:
                warmup_stream = graph_warmup_stream(self.device)
                warmup_stream.wait_stream(original_stream)
                with torch.cuda.stream(warmup_stream):
                    for _ in range(2):
                        self._phase_aligned_output(static_audio, block_size)
                original_stream.wait_stream(warmup_stream)
                graph = torch.cuda.CUDAGraph()
                with torch.cuda.graph(graph, pool=pool):
                    output = self._phase_aligned_output(static_audio, block_size)
                cache = (key, static_audio, graph, output)
                self._sola_graph_cache = cache
                torch.cuda.empty_cache()
            except (RuntimeError, torch.OutOfMemoryError) as error:
                print(
                    f"[!] Warning: CUDA/HIP output graph capture failed ({error}); "
                    "falling back to eager phase alignment.",
                    flush=True,
                )
                self._sola_graph_failed = True
                self._sola_graph_cache = None
            finally:
                if warmup_stream is not None:
                    original_stream.wait_stream(warmup_stream)
                torch.cuda.set_stream(original_stream)
                self.sola_buffer.copy_(saved)
            if self._sola_graph_failed:
                return self._phase_aligned_output(audio, block_size)
        cache[1].copy_(audio)
        cache[2].replay()
        return cache[3]

    def _run_unified_step(self, block_size, index_rate, protect, volume_envelope):
        rt = self.vc_model
        pipe = rt.pipeline
        circular_write(rt._gpu_in_16k, rt.convert_buffer)
        audio_model = pipe._voice_conversion(
            rt.convert_buffer,
            rt.pitch_buffer,
            rt.pitchf_buffer,
            p_len=rt.convert_feature_size_16k,
            skip_head=rt.skip_head,
            return_length=rt.return_length,
            protect=protect,
            volume_envelope=volume_envelope,
            index_rate=index_rate,
            block_size_16k=rt.block_frame_16k,
        )
        audio_out = rt.resample_to_output(audio_model)
        return self._phase_aligned_output(audio_out, block_size)

    def _try_unified_graph(
        self,
        audio_input: np.ndarray,
        audio_16k: np.ndarray,
        block_size: int,
        f0_up_key: int,
        index_rate: float,
        protect: float,
        volume_envelope: float,
    ):
        rt = self.vc_model
        pipe = rt.pipeline
        if self._unified_graph_failed or not pipe._graph_supported or pipe._graph_failed:
            return None
        if pipe.f0_method not in ("fcpe", "rmvpe"):
            return None
        if index_rate > 0 and pipe.index.loaded and not pipe.index.is_gpu:
            self._unified_graph_cache = None
            return None

        # Copy 16 kHz audio block into static GPU input buffer.
        if audio_16k is not None and audio_16k.shape[0] == rt.block_frame_16k:
            if rt._pinned_in_16k is not None:
                rt._pinned_in_16k.copy_(
                    torch.from_numpy(np.ascontiguousarray(audio_16k, dtype=np.float32))
                )
                rt._gpu_in_16k.copy_(rt._pinned_in_16k, non_blocking=True)
            else:
                rt._gpu_in_16k.copy_(
                    torch.from_numpy(np.ascontiguousarray(audio_16k, dtype=np.float32))
                )
        else:
            resampled = rt.resample_in(
                torch.as_tensor(audio_input, dtype=torch.float32, device=self.device)
            )
            if resampled.shape[0] != rt.block_frame_16k:
                return None
            rt._gpu_in_16k.copy_(resampled)

        if rt.input_sensitivity > 1e-4:
            vol = max(torch.sqrt(torch.square(rt._gpu_in_16k).mean()).item(), 0.0)
            if vol < rt.input_sensitivity:
                return self.process_silence(block_size), vol
        else:
            vol = 1.0

        # A new utterance must not replay overlap already drained by the gate.
        remaining = self._tail_remaining
        if 0 < remaining < self.crossfade_frame:
            self.sola_buffer.zero_()

        pipe._f0_scale.fill_(2.0 ** (f0_up_key / 12.0))
        key = (
            rt._gpu_in_16k.data_ptr(),
            rt.convert_buffer.data_ptr(),
            rt.pitch_buffer.data_ptr(),
            rt.pitchf_buffer.data_ptr(),
            self.sola_buffer.data_ptr(),
            block_size,
            pipe.index_generation,
            protect,
            volume_envelope,
            id(pipe.vc.net_g),
            id(pipe.hubert_model),
            id(pipe.f0_model),
            pipe.index.loaded,
            pipe.dtype,
            pipe.embedder_dtype,
        )
        cache = self._unified_graph_cache
        if cache is None or cache[0] != key:
            if cache is not None:
                # Rotate the private pool whenever the sole unified graph is replaced.
                pipe._release_graphs(self._release_graphs)
                pipe._new_graph_pool()
                if not pipe._graph_supported:
                    return None
            saved_conv = rt.convert_buffer.clone()
            saved_pitch = rt.pitch_buffer.clone()
            saved_pitchf = rt.pitchf_buffer.clone()
            saved_sola = self.sola_buffer.clone()
            original_stream = torch.cuda.current_stream(self.device)
            warmup_stream = None
            try:
                warmup_stream = graph_warmup_stream(self.device)
                warmup_stream.wait_stream(original_stream)
                with torch.cuda.stream(warmup_stream):
                    for _ in range(2):
                        self._run_unified_step(
                            block_size, index_rate, protect, volume_envelope
                        )
                original_stream.wait_stream(warmup_stream)
                graph = torch.cuda.CUDAGraph()
                with torch.cuda.graph(graph, pool=pipe._graph_pool):
                    output = self._run_unified_step(
                        block_size, index_rate, protect, volume_envelope
                    )
                cache = (key, graph, output)
                self._unified_graph_cache = cache
                torch.cuda.empty_cache()
            except (RuntimeError, torch.OutOfMemoryError) as error:
                print(
                    f"[!] Warning: Unified CUDA/HIP graph capture failed ({error}); "
                    "falling back to split graph / eager mode.",
                    flush=True,
                )
                self._unified_graph_failed = True
                self._unified_graph_cache = None
            finally:
                if warmup_stream is not None:
                    original_stream.wait_stream(warmup_stream)
                torch.cuda.set_stream(original_stream)
                rt.convert_buffer.copy_(saved_conv)
                rt.pitch_buffer.copy_(saved_pitch)
                rt.pitchf_buffer.copy_(saved_pitchf)
                self.sola_buffer.copy_(saved_sola)
            if self._unified_graph_failed:
                return None

        cache[1].replay()
        aligned = cache[2]
        self._tail_remaining = self.crossfade_frame
        if self._pinned_out is not None and aligned.shape[0] == self._pinned_out.shape[0]:
            self._pinned_out.copy_(aligned, non_blocking=False)
            return self._pinned_out.numpy().copy(), vol
        return aligned.cpu().numpy(), vol

    @torch.no_grad()
    def process_audio(
        self,
        audio_input: np.ndarray,
        f0_up_key: int = 0,
        index_rate: float = 0.5,
        protect: float = 0.5,
        volume_envelope: float = 1,
        audio_16k: np.ndarray = None,
    ):
        self.prepare_index(index_rate)
        block_size = audio_input.shape[0]
        unified = self._try_unified_graph(
            audio_input,
            audio_16k,
            block_size,
            f0_up_key,
            index_rate,
            protect,
            volume_envelope,
        )
        if unified is not None:
            return unified

        audio, vol = self.vc_model.inference(
            audio_input,
            f0_up_key,
            index_rate,
            protect,
            volume_envelope,
            audio_16k=audio_16k,
        )

        if audio is None:
            return self.process_silence(block_size), vol

        # A new utterance must not replay overlap already drained by the gate.
        remaining = self._tail_remaining
        if 0 < remaining < self.crossfade_frame:
            self.sola_buffer.zero_()

        if self.vc_model.pipeline._graph_cache is None or self._sola_graph_failed:
            self._sola_graph_cache = None
            aligned = self._phase_aligned_output(audio, block_size)
        else:
            aligned = self._graph_phase_output(audio, block_size)
        self._tail_remaining = self.crossfade_frame
        if self._pinned_out is not None and aligned.shape[0] == self._pinned_out.shape[0]:
            self._pinned_out.copy_(aligned, non_blocking=False)
            return self._pinned_out.numpy().copy(), vol
        return aligned.cpu().numpy(), vol

    @torch.no_grad()
    def process_silence(self, block_size):
        """Advance the mic gate without resampling or running the networks."""
        output = np.zeros(block_size, dtype=np.float32)
        remaining = self._tail_remaining
        if remaining:
            count = min(block_size, remaining)
            start = self.crossfade_frame - remaining
            end = start + count
            tail = self.sola_buffer[start:end] * self.fade_out_window[start:end]
            output[:count] = tail.cpu().numpy()
            self._tail_remaining -= count
            self._clear_model_context()
            if not self._tail_remaining:
                self.sola_buffer.zero_()
        return output

    def _clear_model_context(self):
        model = self.vc_model
        model.convert_buffer.zero_()
        model.pitch_buffer.zero_()
        model.pitchf_buffer.zero_()

    def reset(self):
        self._clear_model_context()
        self.sola_buffer.zero_()
        self._tail_remaining = 0

    def _release_graphs(self):
        """Drop users of the pipeline pool before replacing any captured storage."""
        for attr, idx in (("_unified_graph_cache", 1), ("_sola_graph_cache", 2)):
            cache = getattr(self, attr, None)
            setattr(self, attr, None)
            if cache is not None:
                graph = cache[idx]
                if hasattr(graph, "reset"):
                    try:
                        graph.reset()
                    except Exception:
                        pass

    def close(self):
        if self.vc_model is not None and self.vc_model.pipeline is not None:
            self.vc_model.pipeline.close(before_release=self._release_graphs)

    def prepare_index(self, rate):
        self.vc_model.pipeline.prepare_index(rate, before_release=self._release_graphs)

    def warmup(self, progress_cb=None, cancel_event=None, **kwargs):
        """Warm the full inference path before accepting microphone blocks."""
        model = self.vc_model
        threshold = model.input_sensitivity
        model.input_sensitivity = -1
        phase = np.arange(self.block_frame, dtype=np.float32) * (
            2 * np.pi * 220 / AUDIO_SAMPLE_RATE
        )
        tone = 0.08 * np.sin(phase)
        if "audio_16k" not in kwargs and model.block_frame_16k > 0:
            phase_16k = np.arange(model.block_frame_16k, dtype=np.float32) * (
                2 * np.pi * 220 / SAMPLE_RATE
            )
            kwargs["audio_16k"] = (0.08 * np.sin(phase_16k)).astype(np.float32)
        try:
            if cancel_event is not None and cancel_event.is_set():
                raise InterruptedError("已取消模型预热")
            if progress_cb is not None:
                progress_cb("正在预热 GPU 推理图...")
            output, _ = self.process_audio(tone, **kwargs)
            if not np.isfinite(output).all():
                raise RuntimeError("Model warmup produced non-finite audio")
        finally:
            model.input_sensitivity = threshold
        self.reset()
