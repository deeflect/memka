"""Rebuild the embedded English WordPiece table with Python 3 and NumPy."""
import hashlib
import json
from pathlib import Path
import struct
import urllib.request

import numpy as np

ROOT = Path(__file__).resolve().parents[1]
MODEL = "minishlab/potion-base-8M"
REV = "bf8b056651a2c21b8d2565580b8569da283cab23"
DIMS = 128


def read(name, sha):
    path = ROOT / ".local" / "model" / name
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        with urllib.request.urlopen(
            f"https://huggingface.co/{MODEL}/resolve/{REV}/{name}", timeout=60
        ) as r:
            data = r.read()
    else:
        data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != sha:
        raise ValueError(f"{name}: unexpected SHA-256")
    if not path.exists():
        path.write_bytes(data)
    return data


def main():
    tokenizer = json.loads(read("tokenizer.json", "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50"))
    data = read("model.safetensors", "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2")
    header_size, = struct.unpack_from("<Q", data)
    tensor = json.loads(data[8:8 + header_size])["embeddings"]
    assert tensor["dtype"] == "F32" and tensor["data_offsets"] == [0, len(data) - 8 - header_size]
    vectors = np.frombuffer(data, "<f4", offset=8 + header_size).reshape(tensor["shape"])
    vocab = tokenizer["model"]["vocab"]
    keys = sorted(word for word in vocab if word.removeprefix("##").isascii()
                  and word.removeprefix("##").isalpha())
    # The upstream PCA axes are ordered by variance. Per-row scaling preserves
    # the model's learned differences in word importance when pooling tokens.
    rows = vectors[[vocab[word] for word in keys], :DIMS]
    scales = abs(rows).max(axis=1) / np.float32(7)
    assert np.all(scales > 0)
    quant = np.rint(rows / scales[:, None]).astype(np.int8).view(np.uint8) & 15
    packed = quant[:, ::2] | (quant[:, 1::2] << 4)
    offsets = np.zeros(len(keys) + 1, dtype="<u4")
    offsets[1:] = np.cumsum([len(word) for word in keys])
    output = (struct.pack("<I", len(keys)) + offsets.tobytes() + "".join(keys).encode("ascii")
              + scales.astype("<f4").tobytes() + packed.tobytes())
    (ROOT / "src" / "lexicon.bin").write_bytes(output)
    print(f"{len(keys)} pieces, {len(output)} bytes, sha256 {hashlib.sha256(output).hexdigest()}")


if __name__ == "__main__":
    main()
