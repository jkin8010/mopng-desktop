#!/usr/bin/env python3
"""Export BiRefNet v2 (ZhengPeng7/BiRefNet-V2-*) to ONNX for Mopng.

BiRefNet v2 ships as a HuggingFace custom-architecture repo (modeling_birefnet_v2.py,
model.safetensors) — there is no official ONNX. This script loads it with
trust_remote_code and freezes it into a single-input/single-output graph:

    image : float32 [1, 3, 1024, 1024]   RGB / 255 then ImageNet mean/std
    mask  : float32 [1, 1, 1024, 1024]   sigmoid-applied foreground mask

The model forward returns a list of supervision heads; only the last one (the final
logit map) is exported, sigmoid applied.

Usage:
    python scripts/export_birefnet_v2_onnx.py                       # DIS5K general
    python scripts/export_birefnet_v2_onnx.py --repo ZhengPeng7/BiRefNet-V2_lite-DIS5K \
        --out birefnet_v2_lite.onnx

Then copy the .onnx into the app models dir (see get_model_dir) or set MODEL_URL.
"""
from __future__ import annotations

import argparse
from pathlib import Path

import torch
import torch.nn as nn


# The upstream model zoo keeps one HuggingFace repo per task/size; each maps to a
# distinct Mopng model id and onnx filename (see registry::default_descriptors).
VARIANTS = {
    "dis5k": ("ZhengPeng7/BiRefNet-V2-DIS5K", "birefnet_v2.onnx"),
    "lite": ("ZhengPeng7/BiRefNet-V2_lite-DIS5K", "birefnet_v2_lite.onnx"),
    "cod": ("ZhengPeng7/BiRefNet-V2-COD", "birefnet_v2_cod.onnx"),
    "hrsod": ("ZhengPeng7/BiRefNet-V2-HRSOD", "birefnet_v2_hrsod.onnx"),
}


class ExportWrapper(nn.Module):
    """Return sigmoid(final head) only — the supervision heads are training-only."""

    def __init__(self, model: nn.Module) -> None:
        super().__init__()
        self.model = model

    def forward(self, image: torch.Tensor) -> torch.Tensor:
        preds = self.model(image)
        return torch.sigmoid(preds[-1])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--variant",
        default="dis5k",
        choices=sorted(VARIANTS),
        help="upstream checkpoint to export; sets --repo and --out when they are not given",
    )
    parser.add_argument("--repo", default=None, help="override the HuggingFace repo id")
    parser.add_argument("--out", default=None, help="override the output filename")
    parser.add_argument("--image-size", type=int, default=1024)
    parser.add_argument("--opset", type=int, default=17)
    parser.add_argument(
        "--dynamo",
        action="store_true",
        help="use the torch.export exporter (needed for SGG window attention, "
        "whose nn.Unfold the legacy exporter cannot trace)",
    )
    parser.add_argument("--cache", default=None, help="HF cache dir (HF_HOME)")
    parser.add_argument(
        "--endpoint",
        default="https://hf-mirror.com",
        help="Hub endpoint; defaults to the mainland mirror. Use "
        "https://huggingface.co for the origin, or https://modelscope.cn (v2 is not "
        "mirrored there — only Comfy-Org safetensors are).",
    )
    args = parser.parse_args()

    import os

    repo, default_out = VARIANTS[args.variant]
    repo = args.repo or repo
    out_name = args.out or default_out

    if args.cache:
        os.environ["HF_HOME"] = args.cache
    os.environ["HF_ENDPOINT"] = args.endpoint

    from transformers import AutoModelForImageSegmentation

    print(f"loading {repo} (variant {args.variant})")
    model = AutoModelForImageSegmentation.from_pretrained(
        repo, trust_remote_code=True
    ).eval()
    params = sum(p.numel() for p in model.parameters())
    print(f"params {params / 1e6:.1f}M ({params * 4 / 2**20:.0f} MB fp32)")

    wrapper = ExportWrapper(model).eval()
    dummy = torch.zeros(1, 3, args.image_size, args.image_size, dtype=torch.float32)
    with torch.no_grad():
        out = wrapper(dummy)
    print(f"graph sanity check: mask={tuple(out.shape)}")

    out_path = Path(out_name).expanduser().resolve()
    torch.onnx.export(
        wrapper,
        dummy,
        str(out_path),
        input_names=["image"],
        output_names=["mask"],
        opset_version=args.opset,
        do_constant_folding=True,
        dynamo=args.dynamo,
    )
    # The torch.export path spills the weights into <out>.data (external data).
    # Fold them back so the app can look for one file, whatever it is renamed to.
    sidecar = Path(str(out_path) + ".data")
    if sidecar.exists():
        import onnx

        print("consolidating external data into a single .onnx")
        merged = onnx.load(str(out_path))
        out_path.unlink()
        sidecar.unlink()
        onnx.save(merged, str(out_path))

    print(f"wrote {out_path} ({out_path.stat().st_size / 2**20:.0f} MB)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
