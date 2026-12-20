# /// script
# requires-python = ">=3.11"
# dependencies = ["numpy", "zxing-cpp>=3.2"]
# ///
"""
Encode random inputs with this crate and read the symbols with zxing-cpp.

This finds errors that the encoder and the decoder of this crate share. Run it before each
release, it needs about a minute:

    uv run extra/compare_zxing/compare.py

It compares the bytes, the ECIs and the symbology identifier, which tells the meaning of FNC1.
It also checks that zxing-cpp did not have to correct an error in the symbol.

If there is a difference, the script shows the line for the helper program `src/main.rs`, which
also explains the format of the line.
"""

import argparse
import collections
import importlib.metadata
import pathlib
import random
import subprocess
import sys
import time
from typing import Any, cast

import numpy as np
import zxingcpp

ROOT = pathlib.Path(__file__).resolve().parents[2]
TARGET = ROOT / "target" / "compare_zxing"

NUM_SIZES = 48
BATCH = 10_000
MAX_SHOWN = 10
# Inputs with at most this many bytes, FNC1 and ECIs fit into the largest symbol in ASCII
ALWAYS_FITS = 300

GS = b"\x1d"
# Characters that one encodation type encodes well, and digits and bytes for the others
ALPHABETS = [
    b"0123456789",
    b"ABCXYZ 0189",
    b"abcxyz 0189",
    b"ABCXYZ 0189*>\r",
    b"ABCXYZ 0189.:/+-()@^",
    b"\x80\x8b\xa0\xc1\xe4\xfe\xff",
    b"aA0!~_\x00\x1d\x1e\x04\\",
    bytes(range(256)),
]
# The rectangles of ISO/IEC 16022. All others are DMRE (ISO/IEC 21471).
RECTANGLES = {"8x18", "8x32", "12x26", "12x36", "16x36", "16x48"}
MACRO_HEADERS = [b"[)>\x1e05\x1d", b"[)>\x1e06\x1d"]
MACRO_TRAILER = b"\x1e\x04"

# A segment is "D" with bytes, "F" for FNC1, or "E" with an ECI number
Segment = tuple[str, bytes | int]


def random_data(rng: random.Random) -> bytes:
    """Some runs of characters, mostly short, because the end of the data has the most rules."""
    length = rng.randint(1, rng.choices([12, 30, 150, 1600], [50, 35, 13, 2])[0])
    data = b""
    while len(data) < length:
        run = rng.randint(1, min(length - len(data), rng.choice([3, 12, 1600])))
        data += bytes(rng.choices(rng.choice(ALPHABETS), k=run))
    return data


def random_segments(rng: random.Random) -> list[Segment]:
    kind = rng.random()
    if kind < 0.7:
        return [("D", random_data(rng))]
    if kind < 0.75:
        return [("D", rng.choice(MACRO_HEADERS) + random_data(rng) + MACRO_TRAILER)]
    segments: list[Segment] = []
    for _ in range(rng.randint(1, 3)):
        # zxing-cpp ignores an ECI without data after it, so data always follows
        control = rng.choice(["", "F", "E", "EF", "FE"])
        for letter in control:
            segments.append(("F", b"") if letter == "F" else ("E", random_eci(rng)))
        segments.append(("D", random_data(rng)))
    if rng.random() < 0.2:
        segments.append(("F", b""))
    return segments


def random_eci(rng: random.Random) -> int:
    # The number of codewords changes at 127 and 16383
    return rng.choice([3, 26, 126, 127, 128, 16382, 16383, 16384, 999_999, rng.randint(0, 999_999)])


def to_line(types: str, size: str, macros: bool, segments: list[Segment]) -> str:
    fields = [letter + (value.hex() if isinstance(value, bytes) else str(value)) for letter, value in segments]
    return f"{types} {size} {int(macros)} {','.join(fields)}"


def is_dmre(size: str) -> bool:
    height, width = size.split("x")
    return height != width and size not in RECTANGLES


def join_data(segments: list[Segment]) -> list[Segment]:
    """Join data segments that follow each other. They give the same symbol as one segment."""
    joined: list[Segment] = []
    for letter, value in segments:
        if letter == "D" and joined and joined[-1][0] == "D":
            before = joined.pop()[1]
            assert isinstance(before, bytes) and isinstance(value, bytes)
            value = before + value
        joined.append((letter, value))
    return joined


def expected_result(segments: list[Segment], size: str) -> bytes:
    """The symbology identifier and the data, in the format of `TextMode.HexECI`."""
    segments = join_data(segments)
    has_eci = any(letter == "E" for letter, _ in segments)
    letters = "".join(letter for letter, _ in segments)

    def result(modifier: int, skip: int | None) -> bytes:
        data = b""
        for i, (letter, value) in enumerate(segments):
            if isinstance(value, int):
                data += b"\\%06d" % value
            elif letter == "D":
                data += value.replace(b"\\", b"\\\\") if has_eci else value
            elif i != skip:
                data += GS
        if has_eci:
            modifier += 3
            if letters.lstrip("F")[0] != "E":
                data = b"\\000003" + data
        if is_dmre(size):
            modifier += 6
        return b"]d%X" % modifier + data

    if letters[0] == "F":
        return result(2, 0)
    if letters.startswith("DF"):
        first = segments[0][1]
        assert isinstance(first, bytes)
        # FNC1 as the second codeword has a special meaning. ISO/IEC 16022 allows all ASCII
        # characters before it, but zxing-cpp only letters and two digits.
        if (len(first) == 1 and first.isalpha()) or (len(first) == 2 and first.isdigit()):
            return result(3, 1)
    return result(1, None)


def read(pixels: str, width: int) -> tuple[bytes, str, float] | None:
    """Return the data, the size, and the part of the error correction that was not used."""
    modules = np.frombuffer(pixels.encode(), dtype=np.uint8).reshape(-1, width) - ord("0")
    image = np.ascontiguousarray(255 * (1 - np.pad(modules, 2)), dtype=np.uint8)
    barcodes = zxingcpp.read_barcodes(
        image,
        formats=zxingcpp.BarcodeFormats([zxingcpp.BarcodeFormat.DataMatrix]),
        text_mode=zxingcpp.TextMode.HexECI,
        is_pure=True,
    )
    if len(barcodes) != 1:
        return None
    extra = cast(dict[str, Any], barcodes[0].extra)
    return bytes.fromhex(barcodes[0].text), extra["Version"], extra["UEC"]


def check(line: str, output: str, segments: list[Segment]) -> tuple[str, str]:
    """Return the kind of result, and for a good one the symbol size, else the details."""
    if output == "-":
        types, size, _, _ = line.split(" ")
        length = sum(len(value) if isinstance(value, bytes) and value else 4 for _, value in segments)
        if "A" in types and size == "-" and length <= ALWAYS_FITS:
            return "wrongly not encoded", ""
        return "not encodable", ""
    width, pixels = output.split(" ")
    result = read(pixels, int(width))
    if result is None:
        return "not read", ""
    data, size, unused_correction = result
    expected = expected_result(segments, size)
    if data != expected:
        return "different", f"expected {expected!r}\n  zxing-cpp {data!r}"
    if unused_correction != 1.0:
        return "corrected", f"unused error correction {unused_correction}"
    return "same", size


def main() -> int:
    parser = argparse.ArgumentParser(description="Encode random inputs and read them with zxing-cpp.")
    parser.add_argument("--count", type=int, default=600_000, help="number of inputs")
    parser.add_argument("--seed", type=int, default=random.randrange(2**32), help="seed of the random inputs")
    args = parser.parse_args()

    manifest = pathlib.Path(__file__).with_name("Cargo.toml")
    command = ["cargo", "build", "--release", "--quiet", "--manifest-path", manifest, "--target-dir", TARGET]
    subprocess.run(command, check=True)
    print(f"zxing-cpp {importlib.metadata.version('zxing-cpp')}, seed {args.seed}, {args.count} inputs")

    rng = random.Random(args.seed)
    start = time.monotonic()
    kinds: collections.Counter[str] = collections.Counter()
    sizes: collections.Counter[str] = collections.Counter()
    shown = 0
    for first in range(0, args.count, BATCH):
        inputs = []
        for _ in range(min(BATCH, args.count - first)):
            types = "ACTXEB"
            if rng.random() < 0.5:
                types = "".join(rng.sample(types, rng.randint(1, 6)))
            size = "-" if rng.random() < 0.6 else str(rng.randrange(NUM_SIZES))
            segments = random_segments(rng)
            inputs.append((to_line(types, size, rng.random() < 0.8, segments), segments))
        text = "".join(line + "\n" for line, _ in inputs)
        helper = TARGET / "release" / "compare_zxing"
        outputs = subprocess.run([helper], input=text, stdout=subprocess.PIPE, text=True, check=True).stdout
        for (line, segments), output in zip(inputs, outputs.splitlines(), strict=True):
            kind, details = check(line, output, segments)
            kinds[kind] += 1
            if kind == "same":
                sizes[details] += 1
            elif kind != "not encodable":
                shown += 1
                if shown <= MAX_SHOWN:
                    print(f"{kind}: {line}\n  {details}")

    errors = args.count - kinds["same"] - kinds["not encodable"]
    print(f"{dict(kinds)}, {len(sizes)} symbol sizes, {time.monotonic() - start:.0f} s")
    if errors:
        print(f"{errors} errors")
        return 1
    print("No differences")
    return 0


if __name__ == "__main__":
    sys.exit(main())
