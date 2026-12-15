"""Download and verify just the ONNX exports and metadata used by scan.py."""
import hashlib
from pathlib import Path

import requests

PIXAI = ("nocturna/pixai-tagger-v1.0-onnx/resolve/"
         "2d0a6a9e85c0152212e07d0c6529bda4ccac21f4")
CCIP = ("deepghs/ccip_onnx/resolve/"
        "eb2acdd29af1703388d3d0c04221add322bc9110/ccip-caformer_b36-24")
FILES = [
    (PIXAI, "config.json", "f8a19b38661c37dc5fd519f2137be70f6f897972021b4ebc17b7d35a0e27b9dd"),
    (PIXAI, "model.onnx", "b92931bb37dc464697be6e79c963d4cb456dc260936e936a040b0a79845df31c"),
    (CCIP, "model_feat.onnx", "c1e7333a55c2ad9e03cd340c635e96c9c1d86f0836fa7eae65720e7c9c94ee51"),
    (CCIP, "model_metrics.onnx", "816f291e385e854896276ff283dc83eac4966e5f51ab10260fee50de3ca9b8e3"),
    (CCIP, "metrics.json", "5e4a1cdb81053acfbab36980ca3b5ec6ca545cb73f3a38d5b114ddbd5c6ab60a"),
]


def download(root):
    root.mkdir(exist_ok=True, parents=True)
    for repo, name, expected in FILES:
        target = root / name
        if target.exists():
            with target.open("rb") as f:
                if hashlib.file_digest(f, "sha256").hexdigest() == expected:
                    continue
            raise ValueError(f"Unexpected existing file {target}. Move it before downloading.")
        print(f"Downloading {name}", flush=True)
        tmp = target.with_suffix(".partial")
        sha = hashlib.sha256()
        with requests.get(f"https://huggingface.co/{repo}/{name}", stream=True, timeout=90) as r:
            r.raise_for_status()
            with tmp.open("wb") as f:
                for chunk in r.iter_content(1024 * 1024):
                    sha.update(chunk)
                    f.write(chunk)
        if sha.hexdigest() != expected:
            raise ValueError(f"Checksum mismatch for {name}")
        tmp.replace(target)


if __name__ == "__main__":
    download(Path("worker/models"))
