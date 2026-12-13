import torch
from typing import Optional
from rvc.lib.algorithm.generators.hifigan_mrf import HiFiGANMRFGenerator
from rvc.lib.algorithm.generators.hifigan_nsf import HiFiGANNSFGenerator
from rvc.lib.algorithm.generators.hifigan import HiFiGANGenerator
from rvc.lib.algorithm.generators.refinegan import RefineGANGenerator
from rvc.lib.algorithm.residuals import ResidualCouplingBlock
from rvc.lib.algorithm.encoders import TextEncoder


class Synthesizer(torch.nn.Module):
    """
    Base Synthesizer model.

    Args:
        spec_channels (int): Number of channels in the spectrogram.
        segment_size (int): Size of the audio segment.
        inter_channels (int): Number of channels in the intermediate layers.
        hidden_channels (int): Number of channels in the hidden layers.
        filter_channels (int): Number of channels in the filter layers.
        n_heads (int): Number of attention heads.
        n_layers (int): Number of layers in the encoder.
        kernel_size (int): Size of the convolution kernel.
        resblock (str): Type of residual block.
        resblock_kernel_sizes (list): Kernel sizes for the residual blocks.
        resblock_dilation_sizes (list): Dilation sizes for the residual blocks.
        upsample_rates (list): Upsampling rates for the decoder.
        upsample_initial_channel (int): Number of channels in the initial upsampling layer.
        upsample_kernel_sizes (list): Kernel sizes for the upsampling layers.
        spk_embed_dim (int): Dimension of the speaker embedding.
        gin_channels (int): Number of channels in the global conditioning vector.
        sr (int): Sampling rate of the audio.
        use_f0 (bool): Whether to use F0 information.
        text_enc_hidden_dim (int): Hidden dimension for the text encoder.
        kwargs: Additional keyword arguments.
    """

    def __init__(
        self,
        _spec_channels: int,
        _segment_size: int,
        inter_channels: int,
        hidden_channels: int,
        filter_channels: int,
        n_heads: int,
        n_layers: int,
        kernel_size: int,
        _p_dropout: float,
        _resblock: str,
        resblock_kernel_sizes: list,
        resblock_dilation_sizes: list,
        upsample_rates: list,
        upsample_initial_channel: int,
        upsample_kernel_sizes: list,
        spk_embed_dim: int,
        gin_channels: int,
        sr: int,
        use_f0: bool,
        text_enc_hidden_dim: int = 768,
        vocoder: str = "HiFi-GAN",
    ):
        super().__init__()
        self.use_f0 = use_f0

        self.enc_p = TextEncoder(
            inter_channels,
            hidden_channels,
            filter_channels,
            n_heads,
            n_layers,
            kernel_size,
            text_enc_hidden_dim,
            f0=use_f0,
        )
        print(f"Using {vocoder} vocoder")
        if use_f0:
            if vocoder == "MRF HiFi-GAN":
                self.dec = HiFiGANMRFGenerator(
                    in_channel=inter_channels,
                    upsample_initial_channel=upsample_initial_channel,
                    upsample_rates=upsample_rates,
                    upsample_kernel_sizes=upsample_kernel_sizes,
                    resblock_kernel_sizes=resblock_kernel_sizes,
                    resblock_dilations=resblock_dilation_sizes,
                    gin_channels=gin_channels,
                    sample_rate=sr,
                    harmonic_num=8,
                )
            elif vocoder == "RefineGAN":
                self.dec = RefineGANGenerator(
                    sample_rate=sr,
                    downsample_rates=upsample_rates[::-1],
                    upsample_rates=upsample_rates,
                    start_channels=16,
                    num_mels=inter_channels,
                )
            else:
                self.dec = HiFiGANNSFGenerator(
                    inter_channels,
                    resblock_kernel_sizes,
                    resblock_dilation_sizes,
                    upsample_rates,
                    upsample_initial_channel,
                    upsample_kernel_sizes,
                    gin_channels=gin_channels,
                    sr=sr,
                )
        else:
            if vocoder in ("MRF HiFi-GAN", "RefineGAN"):
                raise ValueError(f"{vocoder} requires pitch guidance")
            self.dec = HiFiGANGenerator(
                inter_channels,
                resblock_kernel_sizes,
                resblock_dilation_sizes,
                upsample_rates,
                upsample_initial_channel,
                upsample_kernel_sizes,
                gin_channels=gin_channels,
            )
        self.flow = ResidualCouplingBlock(
            inter_channels,
            hidden_channels,
            5,
            1,
            3,
            gin_channels=gin_channels,
        )
        self.emb_g = torch.nn.Embedding(spk_embed_dim, gin_channels)

    @torch.jit.export
    def infer(
        self,
        phone: torch.Tensor,
        phone_lengths: torch.Tensor,
        pitch: Optional[torch.Tensor] = None,
        nsff0: Optional[torch.Tensor] = None,
        sid: torch.Tensor = None,
        rate: Optional[torch.Tensor] = None,
        skip_head: Optional[int] = None,
        decoder_fp16: bool = False,
        unpadded: bool = False,
    ):
        """
        Inference of the model.

        Args:
            phone (torch.Tensor): Phoneme sequence.
            phone_lengths (torch.Tensor): Lengths of the phoneme sequences.
            pitch (torch.Tensor, optional): Pitch sequence.
            nsff0 (torch.Tensor, optional): Fine-grained pitch sequence.
            sid (torch.Tensor): Speaker embedding.
            rate (torch.Tensor, optional): Rate for time-stretching.
        """
        latent, nsff0, g, x_mask, z, z_p, m_p, logs_p = self.infer_latent(
            phone, phone_lengths, pitch, nsff0, sid, rate, skip_head, unpadded=unpadded
        )
        # Support FP16 enc_p/flow feeding an FP32 vocoder decoder (eliminates FP16
        # high-frequency quantization hiss while keeping graph capture static).
        dec_anchor = getattr(self.dec, "conv_post", self.dec)
        dec_param = next(dec_anchor.parameters(), None)
        if dec_param is not None and dec_param.dtype != latent.dtype and not decoder_fp16:
            latent = latent.to(dtype=dec_param.dtype)
            if g is not None:
                g = g.to(dtype=dec_param.dtype)
        with torch.autocast(
            device_type=z.device.type,
            dtype=torch.float16,
            enabled=decoder_fp16 and z.device.type == "cuda",
        ):
            o = self.dec(latent, nsff0, g=g) if self.use_f0 else self.dec(latent, g=g)
        return o, x_mask, (z, z_p, m_p, logs_p)

    def infer_latent(
        self,
        phone: torch.Tensor,
        phone_lengths: torch.Tensor,
        pitch: Optional[torch.Tensor] = None,
        nsff0: Optional[torch.Tensor] = None,
        sid: torch.Tensor = None,
        rate: Optional[torch.Tensor] = None,
        skip_head: Optional[int] = None,
        unpadded: bool = False,
    ):
        """Prepare decoder inputs separately for hybrid Torch/ONNX inference."""
        g = self.emb_g(sid).unsqueeze(-1) if self.emb_g.embedding_dim else None
        m_p, logs_p, x_mask = self.enc_p(phone, pitch, phone_lengths, unpadded=unpadded)
        z_p = m_p + torch.exp(logs_p) * torch.randn_like(m_p) * 0.66666
        if x_mask is not None:
            z_p = z_p * x_mask

        if skip_head is not None:
            head = skip_head
        elif rate is not None:
            head = int(z_p.shape[2] * (1.0 - rate.item()))
        else:
            head = 0
        if skip_head is not None or rate is not None:
            z_p = z_p[:, :, head:]
            if x_mask is not None:
                x_mask = x_mask[:, :, head:]
            if self.use_f0 and nsff0 is not None:
                nsff0 = nsff0[:, head:]

        z = self.flow(z_p, x_mask, g=g)
        latent = z * x_mask if x_mask is not None else z
        return latent, nsff0, g, x_mask, z, z_p, m_p, logs_p
