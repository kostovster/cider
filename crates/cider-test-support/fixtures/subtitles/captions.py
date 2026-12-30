#!/usr/bin/env python3
"""usage: captions.py <in.h264> <out.h264> <frames a second>

Puts captions into the pictures of an H.264 stream (Annex B, one slice a
picture, no reordering), as broadcasts carry them: a user-data message before
each picture (ATSC A/53, `GA94`) that holds CEA-608 bytes of field 1, channel 1.
"""
import sys

# (shown from, taken away at), in seconds, and the one or two lines.
CAPTIONS = [
    (2, 4, ["THE FERRY LEAVES AT NINE."]),
    (5, 8, ["[a horn blows]", "Then we have an hour."]),
]
LOAD, ERASE_LOADING, SHOW, ERASE_SHOWN = 0x20, 0x2E, 0x2F, 0x2C
CONTROL = 0x14
# The address of the first column of the two bottom rows.
ROWS = {14: (0x14, 0x50), 15: (0x14, 0x70)}
SLICES = {1, 5}


def control(code):
    # Every control code is sent twice.
    return [(CONTROL, code)] * 2


def load(lines):
    pairs = control(LOAD) + control(ERASE_LOADING)
    for row, line in zip(sorted(ROWS)[-len(lines):], lines):
        pairs += [ROWS[row]] * 2
        codes = line.encode("ascii")
        codes += b"\0" * (len(codes) % 2)
        pairs += zip(codes[::2], codes[1::2])
    return pairs


def with_parity(code):
    return code | (0x80 if bin(code).count("1") % 2 == 0 else 0)


def message(pairs):
    data = b"\xb5\x00\x31GA94\x03" + bytes([0x40 | len(pairs), 0xFF])
    for first, second in pairs:
        data += bytes([0xFC, with_parity(first), with_parity(second)])
    data += b"\xff"
    payload = bytes([4, len(data)]) + data + b"\x80"
    escaped, zeros = bytearray(), 0
    for byte in payload:
        if zeros == 2 and byte <= 3:
            escaped.append(3)
            zeros = 0
        escaped.append(byte)
        zeros = zeros + 1 if byte == 0 else 0
    return b"\0\0\0\1\x06" + bytes(escaped)


def units(stream):
    starts = []
    at = stream.find(b"\0\0\1")
    while at != -1:
        starts.append(at + 3)
        at = stream.find(b"\0\0\1", at + 3)
    for start, following in zip(starts, starts[1:] + [len(stream) + 3]):
        yield stream[start:following - 3].rstrip(b"\0")


def schedule(rate):
    pictures = {}
    for start, end, lines in CAPTIONS:
        pairs = load(lines)
        # Loaded in the second before it is shown, at most 20 pairs a picture.
        for part, picture in enumerate(range((start - 1) * rate, start * rate)):
            pictures[picture] = pairs[part * 20:(part + 1) * 20]
        pictures[start * rate] = control(SHOW)
        pictures[end * rate] = control(ERASE_SHOWN)
    return pictures


def main():
    source, target, rate = sys.argv[1], sys.argv[2], int(sys.argv[3])
    with open(source, "rb") as file:
        stream = file.read()
    pictures, picture, out = schedule(rate), 0, bytearray()
    for unit in units(stream):
        if unit[0] & 0x1F in SLICES:
            out += message(pictures.get(picture, []) or [(0, 0)])
            picture += 1
        out += b"\0\0\0\1" + unit
    with open(target, "wb") as file:
        file.write(out)


main()
