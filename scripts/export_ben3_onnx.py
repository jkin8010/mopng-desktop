#!/usr/bin/env python3
"""Export BEN3 (Background Erase Network) from the official PyTorch checkpoint to ONNX.

Upstream (PramaLLC/BEN3) publishes ben3.pth only, so Mopng needs a one-time local
export. The exported graph takes already-normalized NCHW input and returns the
3 multi-hypothesis masks plus their classifier scores:

    image  : float32 [1, 3, 1024, 1024]   RGB / 255 then ImageNet mean/std
    mask   : float32 [1, 3, 1024, 1024]   sigmoid-applied hypothesis masks
    scores : float32 [1, 3]               classifier logits (argmax = best mask)

Rust side (src-tauri/src/models/ben3.rs) picks the hypothesis channel from the
mask tensor, so no fusion network is required.

Usage:
    python scripts/export_ben3_onnx.py                    # fetch weights, export
    python scripts/export_ben3_onnx.py --pth ./ben3.pth   # use a local checkpoint

Then either copy ben3.onnx into the app models dir or set MODEL_URL in
src-tauri/.env and use the in-app download button.
"""
from __future__ import annotations

import argparse
import sys
import urllib.request
from pathlib import Path

import torch
import torch.nn as nn

# ModelScope is the fast path in mainland China; hf-mirror is the same repo layout
# as huggingface.co, huggingface.co stays as the last resort.
MIRRORS = (
    "https://modelscope.cn/models/PramaLLC/BEN3/resolve/master",
    "https://hf-mirror.com/PramaLLC/BEN3/resolve/main",
    "https://huggingface.co/PramaLLC/BEN3/resolve/main",
)
FILES = ("ben3.py", "ben3.pth")


def fetch_weights(workdir: Path) -> None:
    """Download ben3.py and ben3.pth if missing, trying each mirror in order."""
    for name in FILES:
        target = workdir / name
        if target.exists() and target.stat().st_size > 0:
            continue
        for base in MIRRORS:
            url = f"{base}/{name}"
            print(f"downloading {url}")
            try:
                urllib.request.urlretrieve(url, target)
                break
            except Exception as exc:  # noqa: BLE001 - try the next mirror
                print(f"  failed: {exc}")
        else:
            raise SystemExit(f"could not download {name}")


def adapt_state_dict(state_dict: dict, model_keys: set) -> dict:
    """Bridge the encoder nesting difference between checkpoint and transformers.

    The checkpoint stores the DINOv3 trunk as encoder.layer.*, while current
    transformers wraps it as encoder.model.layer.*. Remap only the keys that
    actually need it, so embeddings/norm keep their original names.
    """
    def fix(key: str) -> str:
        if key in model_keys:
            return key
        for prefix, alt in (("encoder.", "encoder.model."), ("encoder.model.", "encoder.")):
            if key.startswith(prefix):
                candidate = alt + key[len(prefix):]
                if candidate in model_keys:
                    return candidate
        return key

    return {fix(k): v for k, v in state_dict.items()}


class ExportWrapper(nn.Module):
    """Return (sigmoid(masks), scores). Normalization stays outside the graph."""

    def __init__(self, model: nn.Module) -> None:
        super().__init__()
        self.model = model

    def forward(self, image: torch.Tensor):
        masks, scores = self.model(image)
        return torch.sigmoid(masks), scores


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workdir", default=".ben3-export", help="weights cache directory")
    parser.add_argument("--pth", default=None, help="path to an existing ben3.pth")
    parser.add_argument("--out", default="ben3.onnx", help="output ONNX path")
    parser.add_argument("--image-size", type=int, default=1024)
    parser.add_argument("--opset", type=int, default=17)
    args = parser.parse_args()

    workdir = Path(args.workdir).expanduser().resolve()
    workdir.mkdir(parents=True, exist_ok=True)

    if args.pth:
        pth = Path(args.pth).expanduser().resolve()
        if not pth.exists():
            raise SystemExit(f"checkpoint not found: {pth}")
    else:
        fetch_weights(workdir)
        pth = workdir / "ben3.pth"

    # ben3.py must be importable; it is a single self-contained module.
    sys.path.insert(0, str(pth.parent))
    from ben3 import DPTSegmentation  # noqa: E402  (import after sys.path fix)

    model = DPTSegmentation().eval()
    state_dict = torch.load(str(pth), map_location="cpu", weights_only=True)
    state_dict = adapt_state_dict(state_dict, set(model.state_dict().keys()))
    model.load_state_dict(state_dict, strict=True)
    print(f"loaded checkpoint {pth} ({pth.stat().st_size / 2**20:.0f} MB)")

    wrapper = ExportWrapper(model).eval()
    dummy = torch.zeros(1, 3, args.image_size, args.image_size, dtype=torch.float32)

    with torch.no_grad():
        mask, scores = wrapper(dummy)
    print(f"graph sanity check: mask={tuple(mask.shape)} scores={tuple(scores.shape)}")

    out_path = Path(args.out).expanduser().resolve()
    torch.onnx.export(
        wrapper,
        dummy,
        str(out_path),
        input_names=["image"],
        output_names=["mask", "scores"],
        opset_version=args.opset,
        do_constant_folding=True,
        dynamo=False,
    )
    print(f"wrote {out_path} ({out_path.stat().st_size / 2**20:.0f} MB)")
    print("next: copy it into the app models dir as ben3.onnx, or set MODEL_URL in src-tauri/.env")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
