import math
import types
import unittest

import torch
import torchaudio.transforms as tat

from rvc.lib.algorithm.synthesizers import Synthesizer
from rvc.lib.utils import HubertModelWithFinalProj
from rvc.realtime.core import AUDIO_SAMPLE_RATE, Realtime


class ModelRateTests(unittest.TestCase):
    @torch.inference_mode()
    def test_vocoders_produce_ten_milliseconds_per_latent_frame(self):
        rates = [
            (40_000, [10, 10, 2, 2], [16, 16, 4, 4]),
            (44_100, [7, 7, 3, 3], [13, 13, 5, 5]),
            (48_000, [12, 10, 2, 2], [24, 20, 4, 4]),
        ]
        for sample_rate, strides, kernels in rates:
            for use_f0, vocoder in [
                (True, "HiFi-GAN"),
                (False, "HiFi-GAN"),
                (True, "MRF HiFi-GAN"),
            ]:
                with self.subTest(sample_rate=sample_rate, vocoder=vocoder, use_f0=use_f0):
                    model = Synthesizer(
                        17, 16, 8, 16, 24, 2, 1, 3, 0.0, "1", [3],
                        [[1, 3, 5]], strides, 16, kernels, 1, 4, sample_rate,
                        use_f0=use_f0, vocoder=vocoder,
                    ).eval()
                    latent, speaker = torch.zeros(1, 8, 10), torch.zeros(1, 4, 1)
                    if use_f0:
                        pitch = torch.full((1, 10), 220.0)
                        audio = model.dec(latent, pitch, g=speaker)
                    else:
                        audio = model.dec(latent, g=speaker)
                    self.assertEqual(audio.shape, (1, 1, sample_rate // 10))

    @torch.no_grad()
    def test_fp16_synthesizer_with_fp32_m_source_all_vocoders(self):
        device = "cuda:0" if torch.cuda.is_available() else "cpu"
        dtype = torch.float16 if device.startswith("cuda") else torch.float32
        sample_rate = 48_000
        strides = [12, 10, 2, 2]
        kernels = [24, 20, 4, 4]
        for use_f0, vocoder in [
            (True, "HiFi-GAN"),
            (False, "HiFi-GAN"),
            (True, "MRF HiFi-GAN"),
            (True, "RefineGAN"),
        ]:
            with self.subTest(vocoder=vocoder, use_f0=use_f0, device=device, dtype=dtype):
                gin_channels = 256 if vocoder == "RefineGAN" else 16
                inter_channels = 16
                model = Synthesizer(
                    17, 16, inter_channels, 16, 24, 2, 1, 3, 0.0, "1", [3],
                    [[1, 3, 5]], strides, 16, kernels, 1, gin_channels, sample_rate,
                    use_f0=use_f0, text_enc_hidden_dim=16, vocoder=vocoder,
                ).to(device=device, dtype=dtype).eval()
                if dtype == torch.float16 and hasattr(model.dec, "m_source"):
                    model.dec.m_source.float()
                    for param in model.dec.m_source.parameters():
                        self.assertEqual(param.dtype, torch.float32)

                phone = torch.randn(1, 10, 16, device=device, dtype=dtype)
                phone_lengths = torch.tensor([10], device=device, dtype=torch.int64)
                sid = torch.tensor([0], device=device, dtype=torch.int64)
                pitch = torch.full((1, 10), 100, device=device, dtype=torch.int64) if use_f0 else None
                nsff0 = torch.full((1, 10), 220.0, device=device, dtype=torch.float32) if use_f0 else None

                audio = model.infer(phone, phone_lengths, pitch, nsff0, sid)[0]
                self.assertEqual(audio.shape, (1, 1, sample_rate // 10))
                self.assertEqual(audio.dtype, dtype)
                self.assertTrue(torch.isfinite(audio).all().item())

    @torch.inference_mode()
    def test_hubert_output_layer_supports_v1_layer9_early_exit(self):
        cfg = types.SimpleNamespace(
            hidden_size=32,
            num_hidden_layers=12,
            num_attention_heads=4,
            intermediate_size=64,
            classifier_proj_size=16,
            conv_dim=[16, 16],
            conv_stride=[5, 2],
            conv_kernel=[10, 3],
            conv_bias=False,
            feat_extract_norm="group",
            feat_proj_layer_norm=True,
            num_conv_pos_embeddings=8,
            num_conv_pos_embedding_groups=4,
            do_stable_layer_norm=False,
            layer_norm_eps=1e-5,
        )
        model = HubertModelWithFinalProj(cfg).eval()
        wav = torch.randn(1, 1600)
        out_l9 = model(wav, output_layer=9).last_hidden_state
        out_l12 = model(wav).last_hidden_state
        self.assertEqual(out_l9.shape, out_l12.shape)
        self.assertFalse(torch.allclose(out_l9, out_l12))

        # Manual 9-layer pass must match output_layer=9 exactly.
        x = model.feature_extractor(wav).transpose(1, 2)
        x = model.feature_projection(x)
        x = x + model.encoder.pos_conv_embed(x)
        x = model.encoder.layer_norm(x)
        for layer in model.encoder.layers[:9]:
            x = layer(x)
        self.assertTrue(torch.allclose(out_l9, x, atol=1e-6))

    @torch.inference_mode()
    def test_reflect_padded_output_resampler_preserves_length_and_clean_edges(self):
        for sr in (32_000, 40_000):
            with self.subTest(tgt_sr=sr):
                rt = Realtime.__new__(Realtime)
                rt.resample_out = tat.Resample(
                    orig_freq=sr,
                    new_freq=AUDIO_SAMPLE_RATE,
                    lowpass_filter_width=16,
                    rolloff=0.945,
                    dtype=torch.float32,
                )
                gcd_sr = math.gcd(sr, AUDIO_SAMPLE_RATE)
                step_in = sr // gcd_sr
                step_out = AUDIO_SAMPLE_RATE // gcd_sr
                mult = max(1, (64 + step_in - 1) // step_in)
                rt._resample_pad_in = step_in * mult
                rt._resample_pad_out = step_out * mult

                n_in = (sr // 100) * 33
                t_in = torch.arange(n_in, dtype=torch.float32) / sr
                sig = 0.4 * torch.sin(2.0 * math.pi * 440.0 * t_in)
                out = rt.resample_to_output(sig)
                expected_len = (AUDIO_SAMPLE_RATE // 100) * 33
                self.assertEqual(out.shape[0], expected_len)
                # Edge samples must stay clean without zero-pad fade dips.
                t_out = torch.arange(expected_len, dtype=torch.float32) / AUDIO_SAMPLE_RATE
                ideal = 0.4 * torch.sin(2.0 * math.pi * 440.0 * t_out)
                mid_err = torch.sqrt(torch.mean((out[200:-200] - ideal[200:-200]) ** 2)).item()
                edge_err = torch.sqrt(torch.mean((out[:32] - ideal[:32]) ** 2)).item()
                self.assertLess(mid_err, 5e-4)
                self.assertLess(edge_err, 2e-3)

    def test_index_weight_stays_in_place_until_index_buffers_change(self):
        from unittest.mock import Mock
        from rvc.realtime.core import VoiceChanger
        from rvc.realtime.pipeline import Realtime_Pipeline

        pipe = object.__new__(Realtime_Pipeline)
        pipe.device, pipe.dtype = "cpu", torch.float32
        pipe.index = types.SimpleNamespace(load_attempted=True, load=Mock(), unload=Mock())
        pipe._index_rate = 0.0
        weight = pipe._index_weight = torch.zeros(1)
        pipe.index_generation = 1
        pipe._graph_supported = False
        pipe._graph_cache = split = ("key", Mock(), None)
        vc = object.__new__(VoiceChanger)
        vc.vc_model = types.SimpleNamespace(pipeline=pipe)
        vc._unified_graph_cache = unified = ("key", Mock(), None)
        for rate in (0.1, 0.8, 0.55, 0.25):
            vc.prepare_index(rate)
            self.assertIs(pipe._index_weight, weight)
            self.assertIs(pipe._graph_cache, split)
            self.assertIs(vc._unified_graph_cache, unified)
            self.assertEqual(pipe.index_generation, 1)
            self.assertAlmostEqual(weight.item(), rate)
        pipe.index.load.assert_not_called()
        vc.prepare_index(0)
        pipe.index.unload.assert_called_once()
        self.assertEqual(pipe.index_generation, 2)
        self.assertIsNone(pipe._graph_cache)
        self.assertIsNone(vc._unified_graph_cache)
        split[1].reset.assert_called_once()
        unified[1].reset.assert_called_once()

    def test_pool_retired_before_index_replacement_and_failure_falls_back(self):
        from unittest.mock import Mock, patch
        from rvc.realtime.pipeline import Realtime_Pipeline

        events = []
        pipe = object.__new__(Realtime_Pipeline)
        pipe.device, pipe.dtype = "cuda", torch.float32
        pipe._graph_supported, pipe._graph_pool = True, object()
        pipe._index_rate, pipe._index_weight = .5, torch.ones(1)
        pipe.index_generation = 1
        pipe._graph_cache = ("key", Mock(reset=lambda: events.append("split")), None)
        pipe.index = types.SimpleNamespace(load_attempted=True, load=Mock(),
                                           unload=lambda: events.append("unload"))
        with patch("torch.cuda.synchronize", side_effect=lambda _: events.append("sync")), \
             patch("torch.cuda.graph_pool_handle", side_effect=[("fresh",), RuntimeError("pool")]):
            pipe.prepare_index(0, before_release=lambda: events.append("unified"))
            self.assertEqual(events, ["sync", "unified", "split", "unload"])
            self.assertEqual(pipe._graph_pool, ("fresh",))
            pipe.index.load_attempted = False
            pipe.prepare_index(.5)
            self.assertFalse(pipe._graph_supported)
            self.assertIsNone(pipe._graph_pool)
            self.assertEqual(pipe.index_generation, 3)

    def test_unified_graph_key_mismatch_rotates_pool_before_recapture(self):
        from unittest.mock import Mock, patch
        import numpy as np
        from rvc.realtime.core import VoiceChanger
        from rvc.realtime.pipeline import Realtime_Pipeline

        events = []
        pipe = object.__new__(Realtime_Pipeline)
        pipe.device, pipe.dtype, pipe.embedder_dtype = "cuda", torch.float32, torch.float32
        pipe._graph_supported, pipe._graph_failed = True, False
        pipe._graph_pool = ("pool-1",)
        pipe._graph_cache = None
        pipe.f0_method = "fcpe"
        pipe.index = types.SimpleNamespace(loaded=False, is_gpu=False)
        pipe.index_generation = 0
        pipe._f0_scale = torch.ones(1)
        pipe.vc = types.SimpleNamespace(net_g=object())
        pipe.hubert_model = object()
        pipe.f0_model = object()

        vc = object.__new__(VoiceChanger)
        vc.device = "cuda"
        vc._unified_graph_failed = False
        vc._sola_graph_cache = None
        vc._tail_remaining = 0
        vc.crossfade_frame = 4
        vc._pinned_out = None
        vc.sola_buffer = torch.zeros(4)
        vc._unified_graph_cache = ("stale-key", Mock(reset=lambda: events.append("reset-old")), torch.zeros(4))
        rt = types.SimpleNamespace(
            pipeline=pipe,
            block_frame_16k=4,
            _pinned_in_16k=None,
            _gpu_in_16k=torch.zeros(4),
            convert_buffer=torch.zeros(4),
            pitch_buffer=torch.zeros(4),
            pitchf_buffer=torch.zeros(4),
            input_sensitivity=0.0,
        )
        vc.vc_model = rt

        with patch("torch.cuda.synchronize", side_effect=lambda _: events.append("sync")), \
             patch("torch.cuda.graph_pool_handle", side_effect=RuntimeError("no-pool")):
            result = vc._try_unified_graph(
                np.zeros(4, dtype=np.float32),
                np.zeros(4, dtype=np.float32),
                4,
                0,
                0.0,
                0.33,
                1.0,
            )
        self.assertIsNone(result)
        self.assertEqual(events, ["sync", "reset-old"])
        self.assertIsNone(vc._unified_graph_cache)
        self.assertFalse(pipe._graph_supported)

    def test_huggingface_url_candidates_honors_mirror_and_fallbacks(self):
        import os
        from rvc.lib.tools.http_download import huggingface_url_candidates

        prev = os.environ.get("EASY_RVC_HF_ENDPOINT")
        prev_hf = os.environ.get("HF_ENDPOINT")
        try:
            os.environ["EASY_RVC_HF_ENDPOINT"] = "https://hf-mirror.com/"
            urls = huggingface_url_candidates("IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt")
            self.assertEqual(
                urls,
                [
                    "https://hf-mirror.com/IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt",
                    "https://huggingface.co/IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt",
                ],
            )
            os.environ["EASY_RVC_HF_ENDPOINT"] = "https://huggingface.co"
            urls_off = huggingface_url_candidates("IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt")
            self.assertEqual(
                urls_off,
                [
                    "https://huggingface.co/IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt",
                    "https://hf-mirror.com/IAHispano/Applio/resolve/main/Resources/predictors/fcpe.pt",
                ],
            )
        finally:
            if prev is None:
                os.environ.pop("EASY_RVC_HF_ENDPOINT", None)
            else:
                os.environ["EASY_RVC_HF_ENDPOINT"] = prev
            if prev_hf is None:
                os.environ.pop("HF_ENDPOINT", None)
            else:
                os.environ["HF_ENDPOINT"] = prev_hf

    @torch.no_grad()
    def test_fp16_synthesizer_with_fp32_vocoder_all_vocoders(self):
        device = "cuda:0" if torch.cuda.is_available() else "cpu"
        dtype = torch.float16 if device.startswith("cuda") else torch.float32
        sample_rate = 48_000
        strides = [12, 10, 2, 2]
        kernels = [24, 20, 4, 4]
        for use_f0, vocoder in [
            (True, "HiFi-GAN"),
            (False, "HiFi-GAN"),
            (True, "MRF HiFi-GAN"),
            (True, "RefineGAN"),
        ]:
            with self.subTest(vocoder=vocoder, use_f0=use_f0, device=device, dtype=dtype):
                gin_channels = 256 if vocoder == "RefineGAN" else 16
                inter_channels = 16
                model = Synthesizer(
                    17, 16, inter_channels, 16, 24, 2, 1, 3, 0.0, "1", [3],
                    [[1, 3, 5]], strides, 16, kernels, 1, gin_channels, sample_rate,
                    use_f0=use_f0, text_enc_hidden_dim=16, vocoder=vocoder,
                ).to(device=device, dtype=dtype).eval()
                if dtype == torch.float16:
                    model.dec.float()
                    for param in model.dec.parameters():
                        self.assertEqual(param.dtype, torch.float32)

                phone = torch.randn(1, 10, 16, device=device, dtype=dtype)
                phone_lengths = torch.tensor([10], device=device, dtype=torch.int64)
                sid = torch.tensor([0], device=device, dtype=torch.int64)
                pitch = torch.full((1, 10), 100, device=device, dtype=torch.int64) if use_f0 else None
                nsff0 = torch.full((1, 10), 220.0, device=device, dtype=torch.float32) if use_f0 else None

                audio = model.infer(phone, phone_lengths, pitch, nsff0, sid, skip_head=2, unpadded=True)[0]
                self.assertEqual(audio.shape, (1, 1, (sample_rate // 100) * 8))
                self.assertEqual(audio.dtype, torch.float32)
                self.assertTrue(torch.isfinite(audio).all().item())

    @torch.inference_mode()
    def test_hubert_hybrid_fp32_frontend_with_fp16_encoder(self):
        cfg = types.SimpleNamespace(
            hidden_size=32,
            num_hidden_layers=12,
            num_attention_heads=4,
            intermediate_size=64,
            classifier_proj_size=16,
            conv_dim=[16, 16],
            conv_stride=[5, 2],
            conv_kernel=[10, 3],
            conv_bias=False,
            feat_extract_norm="group",
            feat_proj_layer_norm=True,
            num_conv_pos_embeddings=8,
            num_conv_pos_embedding_groups=4,
            do_stable_layer_norm=False,
            layer_norm_eps=1e-5,
        )
        from rvc.configs.config import inference_config
        from rvc.realtime.precision import configure_rocm_fast_backend

        cfg_rt = inference_config()
        device = cfg_rt.device if str(cfg_rt.device).startswith("cuda") else "cpu"
        configure_rocm_fast_backend(device)
        ref = HubertModelWithFinalProj(cfg).to(device=device, dtype=torch.float32).eval()
        hyb = HubertModelWithFinalProj(cfg).to(device=device, dtype=torch.float32).eval()
        hyb.load_state_dict(ref.state_dict())
        hyb.fuse_qkv()
        if device.startswith("cuda"):
            hyb.to(dtype=torch.float16).keep_frontend_fp32()
            self.assertEqual(hyb.feature_extractor.conv_layers[0].conv.weight.dtype, torch.float32)
            self.assertEqual(hyb.feature_projection.projection.weight.dtype, torch.float32)
            self.assertEqual(hyb.encoder.layer_norm.weight.dtype, torch.float16)
        else:
            hyb.keep_frontend_fp32()

        wav = torch.randn(1, 1600, device=device, dtype=torch.float32)
        y_ref_12 = ref(wav).last_hidden_state
        y_hyb_12 = hyb(wav).last_hidden_state
        self.assertTrue(torch.isfinite(y_hyb_12).all().item())
        self.assertTrue(torch.allclose(y_ref_12, y_hyb_12.float(), atol=5e-2))

        y_hyb_9 = hyb(wav, output_layer=9).last_hidden_state
        proj = hyb.final_proj
        y_proj = proj(y_hyb_9.to(dtype=proj.weight.dtype))
        self.assertEqual(y_proj.shape[-1], 16)
        self.assertTrue(torch.isfinite(y_proj).all().item())

    @torch.inference_mode()
    def test_phase_aligned_output_uses_clean_fade_in_when_sola_buffer_is_silent(self):
        from rvc.realtime.core import VoiceChanger

        vc = object.__new__(VoiceChanger)
        vc.device = "cpu"
        vc.block_frame = 256
        vc.crossfade_frame = 64
        vc.sola_search_frame = 16
        vc.generate_strength()

        t = torch.arange(vc.block_frame + vc.crossfade_frame + vc.sola_search_frame, dtype=torch.float32)
        sig = 0.4 * torch.sin(2.0 * math.pi * 300.0 * t / AUDIO_SAMPLE_RATE)
        # First block after silence: sola_buffer is zeros -> must equal clean fade-in (no phase chirp).
        out_onset = vc._phase_aligned_output(sig, vc.block_frame)
        expected_onset = sig[: vc.crossfade_frame] * vc.fade_in_window
        self.assertTrue(torch.allclose(out_onset[: vc.crossfade_frame], expected_onset, atol=1e-6))

        # Second block: sola_buffer now carries energy -> continuous sine wave stitches cleanly.
        sig2 = 0.4 * torch.sin(2.0 * math.pi * 300.0 * (t + vc.block_frame) / AUDIO_SAMPLE_RATE)
        out_cont = vc._phase_aligned_output(sig2, vc.block_frame)
        expected_cont = 0.4 * torch.sin(
            2.0 * math.pi * 300.0 * (torch.arange(vc.block_frame, dtype=torch.float32) + vc.block_frame) / AUDIO_SAMPLE_RATE
        )
        self.assertLess((out_cont - expected_cont).abs().max().item(), 2e-2)
