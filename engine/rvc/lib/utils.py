import json
import os
import types
import warnings
from pathlib import Path

import torch
import torch.nn as nn
import torch.nn.functional as F

warnings.filterwarnings("ignore")


class _ConvLayer(nn.Module):
    def __init__(self, in_ch, out_ch, kernel, stride, bias=False, norm_mode="none"):
        super().__init__()
        self.conv = nn.Conv1d(in_ch, out_ch, kernel, stride=stride, bias=bias)
        self.norm_mode = norm_mode
        if norm_mode == "group":
            self.layer_norm = nn.GroupNorm(num_groups=out_ch, num_channels=out_ch, affine=True)
        elif norm_mode == "layer":
            self.layer_norm = nn.LayerNorm(out_ch, elementwise_affine=True)
        else:
            self.layer_norm = None

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = self.conv(x)
        if self.norm_mode == "group":
            x = self.layer_norm(x)
        elif self.norm_mode == "layer":
            x = self.layer_norm(x.transpose(-2, -1)).transpose(-2, -1)
        return F.gelu(x)


class _FeatureExtractor(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        conv_dim = cfg.conv_dim
        conv_kernel = cfg.conv_kernel
        conv_stride = cfg.conv_stride
        layers = []
        for i, (out_ch, k, s) in enumerate(zip(conv_dim, conv_kernel, conv_stride)):
            in_ch = 1 if i == 0 else conv_dim[i - 1]
            if cfg.feat_extract_norm == "layer":
                norm_mode = "layer"
            elif cfg.feat_extract_norm == "group" and i == 0:
                norm_mode = "group"
            else:
                norm_mode = "none"
            layers.append(_ConvLayer(in_ch, out_ch, k, s, bias=cfg.conv_bias, norm_mode=norm_mode))
        self.conv_layers = nn.ModuleList(layers)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = x.unsqueeze(1)
        for layer in self.conv_layers:
            x = layer(x)
        return x


class _FeatureProjection(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        self.feat_proj_layer_norm = getattr(cfg, "feat_proj_layer_norm", True)
        if self.feat_proj_layer_norm:
            self.layer_norm = nn.LayerNorm(cfg.conv_dim[-1], eps=cfg.layer_norm_eps)
        self.projection = nn.Linear(cfg.conv_dim[-1], cfg.hidden_size)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if self.feat_proj_layer_norm:
            x = self.layer_norm(x)
        return self.projection(x)


class _PositionalConvEmbedding(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        self.conv = nn.Conv1d(
            cfg.hidden_size,
            cfg.hidden_size,
            kernel_size=cfg.num_conv_pos_embeddings,
            padding=cfg.num_conv_pos_embeddings // 2,
            groups=cfg.num_conv_pos_embedding_groups,
        )
        self.num_pad_remove = 1 if cfg.num_conv_pos_embeddings % 2 == 0 else 0

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = self.conv(x.transpose(1, 2))
        if self.num_pad_remove > 0:
            x = x[:, :, : -self.num_pad_remove]
        return F.gelu(x).transpose(1, 2)


class Int8Linear(nn.Module):
    """Per-output-channel symmetric INT8 weight-only Linear layer.

    Cuts Transformer weight VRAM in half with zero external dependencies while staying
    100% compatible with CUDA/HIP Graph capture across NVIDIA, AMD ROCm, MPS, and CPU.
    """

    def __init__(self, linear: nn.Linear, compute_dtype: torch.dtype):
        super().__init__()
        weight = linear.weight.detach().float()
        max_abs = weight.abs().amax(dim=1, keepdim=True).clamp_min(1e-6)
        scale = max_abs / 127.0
        weight_q = torch.clamp(torch.round(weight / scale), -127, 127).to(torch.int8)
        self.register_buffer("weight_q", weight_q)
        self.register_buffer("scale", scale.to(compute_dtype))
        if linear.bias is not None:
            self.register_buffer("bias", linear.bias.detach().to(compute_dtype))
        else:
            self.bias = None

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        w = self.weight_q.to(x.dtype) * self.scale
        return F.linear(x, w, self.bias)


class _SelfAttention(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        self.num_heads = cfg.num_attention_heads
        self.head_dim = cfg.hidden_size // cfg.num_attention_heads
        self.q_proj = nn.Linear(cfg.hidden_size, cfg.hidden_size)
        self.k_proj = nn.Linear(cfg.hidden_size, cfg.hidden_size)
        self.v_proj = nn.Linear(cfg.hidden_size, cfg.hidden_size)
        self.out_proj = nn.Linear(cfg.hidden_size, cfg.hidden_size)
        self.qkv_proj = None

    def fuse_qkv(self) -> nn.Linear:
        """Fuse q_proj, k_proj, v_proj into a single GEMM projection."""
        if self.qkv_proj is not None:
            return self.qkv_proj
        in_features = self.q_proj.in_features
        out_features = self.q_proj.out_features
        has_bias = self.q_proj.bias is not None
        fused = nn.Linear(
            in_features,
            out_features * 3,
            bias=has_bias,
            device=self.q_proj.weight.device,
            dtype=self.q_proj.weight.dtype,
        )
        with torch.no_grad():
            fused.weight.copy_(
                torch.cat([self.q_proj.weight, self.k_proj.weight, self.v_proj.weight], dim=0)
            )
            if has_bias:
                fused.bias.copy_(
                    torch.cat([self.q_proj.bias, self.k_proj.bias, self.v_proj.bias], dim=0)
                )
        self.qkv_proj = fused
        self.q_proj = None
        self.k_proj = None
        self.v_proj = None
        return fused

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        b, t, c = x.shape
        if self.qkv_proj is not None:
            q, k, v = self.qkv_proj(x).chunk(3, dim=-1)
        else:
            q = self.q_proj(x)
            k = self.k_proj(x)
            v = self.v_proj(x)
        q = q.view(b, t, self.num_heads, self.head_dim).transpose(1, 2)
        k = k.view(b, t, self.num_heads, self.head_dim).transpose(1, 2)
        v = v.view(b, t, self.num_heads, self.head_dim).transpose(1, 2)
        out = F.scaled_dot_product_attention(q, k, v)
        return self.out_proj(out.transpose(1, 2).contiguous().view(b, t, c))


class _FeedForward(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        self.intermediate_dense = nn.Linear(cfg.hidden_size, cfg.intermediate_size)
        self.output_dense = nn.Linear(cfg.intermediate_size, cfg.hidden_size)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        return self.output_dense(F.gelu(self.intermediate_dense(x)))


class _EncoderLayer(nn.Module):
    def __init__(self, cfg, stable_ln: bool):
        super().__init__()
        self.stable_ln = stable_ln
        self.attention = _SelfAttention(cfg)
        self.layer_norm = nn.LayerNorm(cfg.hidden_size, eps=cfg.layer_norm_eps)
        self.feed_forward = _FeedForward(cfg)
        self.final_layer_norm = nn.LayerNorm(cfg.hidden_size, eps=cfg.layer_norm_eps)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        if self.stable_ln:
            x = x + self.attention(self.layer_norm(x))
            x = x + self.feed_forward(self.final_layer_norm(x))
        else:
            x = self.layer_norm(x + self.attention(x))
            x = self.final_layer_norm(x + self.feed_forward(x))
        return x


class _Encoder(nn.Module):
    def __init__(self, cfg):
        super().__init__()
        self.stable_ln = bool(getattr(cfg, "do_stable_layer_norm", False))
        self.pos_conv_embed = _PositionalConvEmbedding(cfg)
        self.layer_norm = nn.LayerNorm(cfg.hidden_size, eps=cfg.layer_norm_eps)
        self.layers = nn.ModuleList(
            [_EncoderLayer(cfg, self.stable_ln) for _ in range(cfg.num_hidden_layers)]
        )

    def forward(self, x: torch.Tensor, output_layer: int = None) -> torch.Tensor:
        x = x + self.pos_conv_embed(x)
        if not self.stable_ln:
            x = self.layer_norm(x)
        layers = (
            self.layers[:output_layer]
            if output_layer is not None and 0 < output_layer < len(self.layers)
            else self.layers
        )
        for layer in layers:
            x = layer(x)
        if self.stable_ln:
            x = self.layer_norm(x)
        return x


def _fold_weight_norm_keys(state_dict: dict) -> dict:
    """Fold legacy `weight_g`/`weight_v` or new `parametrizations.weight.original0/1` into `weight`."""
    folded = dict(state_dict)
    for prefix in ("encoder.pos_conv_embed.conv.",):
        g_new = f"{prefix}parametrizations.weight.original0"
        v_new = f"{prefix}parametrizations.weight.original1"
        g_old = f"{prefix}weight_g"
        v_old = f"{prefix}weight_v"
        if g_new in folded and v_new in folded:
            g, v = folded.pop(g_new), folded.pop(v_new)
            folded[f"{prefix}weight"] = torch._weight_norm(v, g, dim=2)
        elif g_old in folded and v_old in folded:
            g, v = folded.pop(g_old), folded.pop(v_old)
            folded[f"{prefix}weight"] = torch._weight_norm(v, g, dim=2)
    return folded


class HubertModelWithFinalProj(nn.Module):
    """Lightweight pure-PyTorch HuBERT/ContentVec inference model (zero `transformers` dependency)."""

    def __init__(self, config):
        super().__init__()
        self.config = config
        self.feature_extractor = _FeatureExtractor(config)
        self.feature_projection = _FeatureProjection(config)
        self.encoder = _Encoder(config)
        self.final_proj = nn.Linear(config.hidden_size, config.classifier_proj_size)

    def fuse_qkv(self):
        """Fuse Q/K/V projections in all 12 encoder layers into single GEMMs."""
        for layer in self.encoder.layers:
            layer.attention.fuse_qkv()
        return self

    def quantize_int8(self, compute_dtype: torch.dtype = torch.float16):
        """Fuse Q/K/V and quantize the 12 Transformer encoder Linear layers (~85M params) to INT8."""
        for layer in self.encoder.layers:
            attn = layer.attention
            fused_qkv = attn.fuse_qkv()
            attn.qkv_proj = Int8Linear(fused_qkv, compute_dtype)
            attn.out_proj = Int8Linear(attn.out_proj, compute_dtype)
            ff = layer.feed_forward
            ff.intermediate_dense = Int8Linear(ff.intermediate_dense, compute_dtype)
            ff.output_dense = Int8Linear(ff.output_dense, compute_dtype)
        return self

    def keep_frontend_fp32(self):
        """Keep the CNN feature extractor and projection LayerNorm in FP32.

        Late feature-extractor layers shrink to ~0.1 amplitude where raw FP16
        rounding error (~10%) gets amplified by LayerNorm and 12 Transformer
        layers into severe phoneme drift.
        """
        self.feature_extractor.float()
        self.feature_projection.float()
        return self

    supports_output_layer = True

    def forward(self, input_values: torch.Tensor, output_layer: int = None):
        fe_dtype = self.feature_extractor.conv_layers[0].conv.weight.dtype
        if input_values.dtype != fe_dtype:
            input_values = input_values.to(dtype=fe_dtype)
        x = self.feature_extractor(input_values).transpose(1, 2)
        x = self.feature_projection(x)
        enc_dtype = self.encoder.layer_norm.weight.dtype
        if x.dtype != enc_dtype:
            x = x.to(dtype=enc_dtype)
        x = self.encoder(x, output_layer=output_layer)
        return types.SimpleNamespace(last_hidden_state=x)

    @classmethod
    def from_pretrained(cls, folder, local_files_only=True):
        del local_files_only
        folder = Path(folder)
        raw_cfg = json.loads((folder / "config.json").read_text(encoding="utf-8"))
        defaults = {
            "hidden_size": 768,
            "num_hidden_layers": 12,
            "num_attention_heads": 12,
            "intermediate_size": 3072,
            "classifier_proj_size": 256,
            "conv_dim": [512, 512, 512, 512, 512, 512, 512],
            "conv_stride": [5, 2, 2, 2, 2, 2, 2],
            "conv_kernel": [10, 3, 3, 3, 3, 2, 2],
            "conv_bias": False,
            "feat_extract_norm": "group",
            "feat_proj_layer_norm": True,
            "num_conv_pos_embeddings": 128,
            "num_conv_pos_embedding_groups": 16,
            "do_stable_layer_norm": False,
            "layer_norm_eps": 1e-5,
        }
        defaults.update(raw_cfg)
        cfg = types.SimpleNamespace(**defaults)
        model = cls(cfg)
        weights_path = folder / "pytorch_model.bin"
        try:
            state = torch.load(weights_path, map_location="cpu", weights_only=True, mmap=True)
        except (TypeError, RuntimeError):
            state = torch.load(weights_path, map_location="cpu", weights_only=True)
        model.load_state_dict(_fold_weight_norm_keys(state), strict=False)
        return model


def get_hubert_model_class():
    return HubertModelWithFinalProj


def load_embedding(
    embedder_model, custom_embedder=None, progress_cb=None, cancel_event=None
):
    from rvc.lib.tools.http_download import download_huggingface_file

    if embedder_model == "custom":
        if custom_embedder and Path(custom_embedder).is_dir():
            return HubertModelWithFinalProj.from_pretrained(custom_embedder)
        embedder_model = "contentvec"

    folders = {
        "contentvec": "contentvec",
        "spin": "spin",
        "spin-v2": "spin-v2",
        "chinese-hubert-base": "chinese_hubert_base",
        "japanese-hubert-base": "japanese_hubert_base",
        "korean-hubert-base": "korean_hubert_base",
    }
    if embedder_model not in folders:
        raise ValueError(f"Unknown voice embedder: {embedder_model}")
    bundled_folder = (
        Path(__file__).resolve().parents[1]
        / "models"
        / "embedders"
        / folders[embedder_model]
    )
    bundled_ready = all(
        (bundled_folder / name).is_file() and (bundled_folder / name).stat().st_size > 0
        for name in ("config.json", "pytorch_model.bin")
    )
    cache_root = os.environ.get("EASY_RVC_CACHE_DIR", "").strip()
    folder = (
        bundled_folder
        if (bundled_ready or not cache_root)
        else Path(cache_root) / "embedders" / folders[embedder_model]
    )
    remote_repo = f"IAHispano/Applio/resolve/main/Resources/embedders/{embedder_model}"
    for name in ("config.json", "pytorch_model.bin"):
        path = folder / name
        if not path.is_file() or path.stat().st_size == 0:
            def _on_progress(received, total, _name=name):
                if progress_cb is None:
                    return
                if total and total > 0:
                    pct = min(100, int(received * 100 / total))
                    progress_cb(f"正在下载 {embedder_model}/{_name} ({pct}%)...")
                else:
                    mb = received / (1024 * 1024)
                    progress_cb(f"正在下载 {embedder_model}/{_name} ({mb:.1f} MB)...")

            download_huggingface_file(
                f"{remote_repo}/{name}",
                path,
                progress=_on_progress,
                cancel_event=cancel_event,
            )
    if cancel_event is not None and cancel_event.is_set():
        raise InterruptedError("已取消模型加载")
    return HubertModelWithFinalProj.from_pretrained(folder)
