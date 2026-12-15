"""Pinned ONNX interfaces. No PyTorch or remote model code on the web server."""
import json

import numpy as np
from PIL import Image

PIXAI = "pixai-v1-2d0a6a9e"
CCIP = "ccip-b36-24-eb2acdd2"


def session(path, device):
    import onnxruntime as ort

    provider = "CUDAExecutionProvider" if device == "cuda" else "CPUExecutionProvider"
    if device == "cuda" and hasattr(ort, "preload_dlls"):
        ort.preload_dlls()
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    model = ort.InferenceSession(str(path), options, providers=[provider])
    if provider not in model.get_providers():
        raise RuntimeError(f"{provider} unavailable, check ONNX Runtime or select --device cpu")
    return model


def pixai_input(image):
    scale = 1008 / max(image.size)
    w, h = (max(1, int(dim * scale)) for dim in image.size)
    canvas = Image.new("RGB", (1008, 1008))
    canvas.paste(image.resize((w, h), Image.Resampling.BILINEAR),
                 ((1008 - w) // 2, (1008 - h) // 2))
    data = np.asarray(canvas, dtype=np.float32) / 127.5 - 1
    return data.transpose(2, 0, 1)[None]


class PixAI:
    def __init__(self, root, device):
        self.config = json.loads((root / "config.json").read_text(encoding="utf-8"))
        self.session = session(root / "model.onnx", device)

    def predict(self, image):
        # nocturna's ONNX export already includes sigmoid.
        scores, = self.session.run(["probs"], {"pixel_values": pixai_input(image)})
        return pixai_tags(scores[0], self.config)


def pixai_tags(scores, config):
    names = config["tags"]
    if len(scores) != len(names) or not np.isfinite(scores).all():
        raise ValueError("Bad PixAI output or vocabulary mismatch")
    results = []
    start = 0
    for category, count in config["tags_split"]:
        end = start + count
        # WD remains the sole rating authority. Avoid conflicting search filters.
        if category != "rating":
            threshold = config["category_best_threshold"][category]
            for offset in np.flatnonzero(scores[start:end] >= threshold):
                i = start + offset
                if not names[i].startswith("-"):
                    results.append(dict(name=names[i], category=category, score=float(scores[i])))
        start = end
    if start != len(names):
        raise ValueError("Bad PixAI category boundaries")
    return sorted(results, key=lambda item: -item["score"])[:128]


def ccip_input(image):
    resized = image.resize((384, 384), Image.Resampling.BILINEAR)
    pixels = np.asarray(resized, dtype=np.float32) / 255
    mean = np.array([0.48145466, 0.4578275, 0.40821073], dtype=np.float32)
    std = np.array([0.26862954, 0.26130258, 0.27577711], dtype=np.float32)
    return ((pixels - mean) / std).transpose(2, 0, 1)[None]


class CCIPIndex:
    def __init__(self, root, device):
        self.encoder = session(root / "model_feat.onnx", device)
        self.metric = session(root / "model_metrics.onnx", "cpu")
        self.threshold = json.loads((root / "metrics.json").read_text())["threshold"]
        self.names = []

    def encode(self, image):
        vectors, = self.encoder.run(["output"], {"input": ccip_input(image)})
        length = np.linalg.norm(vectors[0])
        if vectors.shape != (1, 768) or not np.isfinite(length) or not length:
            raise ValueError("Invalid CCIP vector")
        return vectors[0] / length

    def build(self, references):
        pairs = list(references)
        self.names = [name for name, vector in pairs]
        if pairs:
            self.matrix = np.stack([vector for name, vector in pairs])

    def match(self, vector):
        # The B36 metric is monotone in cosine distance. Rank by dot product,
        # then score just the closest pair instead of allocating an NxN matrix.
        best = int(np.argmax(self.matrix @ vector))
        pair = np.stack([vector, self.matrix[best]])
        distances, = self.metric.run(["output"], {"input": pair})
        distance = float(distances[0, 1])
        if not 0 <= distance <= self.threshold:
            return []
        return [dict(name=self.names[best], category="character", score=1 - distance)]
