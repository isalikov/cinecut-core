"""The pictures of this folder: quarters of four colours made into HEIC (and a grey and a CMYK
JPEG) by macOS's sips, from pictures this script writes. The two colour profiles embedded (Display
P3 and a linear grey) are made here too: no file carries another maker's profile, a name, a date
or a device. Run on macOS with FFmpeg: python3 make.py ."""
import struct, subprocess, sys, zlib, os

OUT = sys.argv[1]
QUAD = [(220, 40, 40), (40, 200, 60), (40, 60, 220), (230, 230, 230)]  # TL, TR, BL, BR


def png(path, w, h, px, kind):
    # kind: 2 RGB8, 6 RGBA8, 0 grey8, "rgb16"
    depth, ct = (16, 2) if kind == "rgb16" else (8, kind)
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            raw += px(x, y)
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, ct, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(raw), 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(data)


def s15(v):
    return struct.pack(">i", round(v * 65536))


def xyz(v):
    return b"XYZ \0\0\0\0" + b"".join(s15(c) for c in v)


D50 = (0.9642, 1.0, 0.8249)


def icc(version, space, tags):
    """An ICC display profile (no date, maker, device or ID) of `tags` (signature, data)."""
    first = 128 + 4 + 12 * len(tags)
    table, body = b"", b""
    for sig, data in tags:
        table += sig + struct.pack(">II", first + len(body), len(data))
        body += data + b"\0" * (-len(data) % 4)
    head = struct.pack(">I", first + len(body)) + b"\0" * 4 + version + b"mntr" + space + b"XYZ "
    head += b"\0" * 12 + b"acsp" + b"\0" * 28 + b"".join(s15(c) for c in D50)
    head += b"\0" * (128 - len(head))
    return head + struct.pack(">I", len(tags)) + table + body


def mul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(3)) for j in range(3)] for i in range(3)]


def inverse(m):
    (a, b, c), (d, e, f), (g, h, i) = m
    det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
    adj = [[e * i - f * h, c * h - b * i, b * f - c * e],
           [f * g - d * i, a * i - c * g, c * d - a * f],
           [d * h - e * g, b * g - a * h, a * e - b * d]]
    return [[v / det for v in row] for row in adj]


def display_p3():
    """Display P3 (version 4): the P3 primaries and D65 adapted to D50 (Bradford), sRGB's curve."""
    xy = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)]
    white = (0.3127 / 0.3290, 1.0, (1 - 0.3127 - 0.3290) / 0.3290)
    m = [[x / y for x, y in xy], [1.0] * 3, [(1 - x - y) / y for x, y in xy]]
    k = [sum(r * w for r, w in zip(row, white)) for row in inverse(m)]
    to_xyz = [[m[i][j] * k[j] for j in range(3)] for i in range(3)]
    bradford = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]]
    cone = lambda v: [sum(r * c for r, c in zip(row, v)) for row in bradford]
    scale = [d / s for d, s in zip(cone(D50), cone(white))]
    chad = mul(inverse(bradford), mul([[scale[i] if i == j else 0 for j in range(3)] for i in range(3)], bradford))
    d50 = mul(chad, to_xyz)
    mluc = lambda t: b"mluc\0\0\0\0" + struct.pack(">II", 1, 12) + b"enUS" + struct.pack(">II", 2 * len(t), 28) + t.encode("utf-16-be")
    curve = b"para\0\0\0\0" + struct.pack(">HH", 3, 0) + b"".join(s15(v) for v in (2.4, 1 / 1.055, 0.055 / 1.055, 1 / 12.92, 0.04045))
    return icc(b"\x04\x30\0\0", b"RGB ", [
        (b"desc", mluc("Display P3 (test)")),
        (b"cprt", mluc("No copyright, use freely")),
        (b"wtpt", xyz(D50)),
        (b"rXYZ", xyz([row[0] for row in d50])),
        (b"gXYZ", xyz([row[1] for row in d50])),
        (b"bXYZ", xyz([row[2] for row in d50])),
        (b"rTRC", curve), (b"gTRC", curve), (b"bTRC", curve),
        (b"chad", b"sf32\0\0\0\0" + b"".join(s15(v) for row in chad for v in row)),
    ])


def grey_linear():
    """A grey profile (version 2) whose values are linear: far from what sRGB's would show."""
    name = b"Grey, linear (test)"
    desc = b"desc\0\0\0\0" + struct.pack(">I", len(name) + 1) + name + b"\0" + b"\0" * (4 + 4 + 2 + 1 + 67)
    return icc(b"\x02\x10\0\0", b"GRAY", [
        (b"desc", desc),
        (b"cprt", b"text\0\0\0\0No copyright, use freely\0"),
        (b"wtpt", xyz(D50)),
        (b"kTRC", b"curv\0\0\0\0" + struct.pack(">IH", 1, 0x0100)),
    ])


def without(d, markers):
    """The JPEG `d` without its segments of `markers`."""
    out, i = bytearray(d[:2]), 2
    while i < len(d):
        m, n = d[i + 1], int.from_bytes(d[i + 2:i + 4], "big")
        if m == 0xDA:
            out += d[i:]
            break
        if m not in markers:
            out += d[i:i + 2 + n]
        i += 2 + n
    return bytes(out)


def quad(w, h, x, y):
    return QUAD[(1 if x >= w // 2 else 0) + (2 if y >= h // 2 else 0)]


def run(*a):
    subprocess.run(a, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def with_orientation(jpg, n):
    """The JPEG with an APP1 Exif segment that holds orientation n, after SOI."""
    d = open(jpg, "rb").read()
    tiff = b"MM\x00\x2a" + struct.pack(">I", 8) + struct.pack(">H", 1)
    tiff += struct.pack(">HHIHH", 0x0112, 3, 1, n, 0) + struct.pack(">I", 0)
    app1 = b"Exif\x00\x00" + tiff
    seg = b"\xff\xe1" + struct.pack(">H", len(app1) + 2) + app1
    open(jpg, "wb").write(d[:2] + seg + d[2:])


tmp = os.path.join(OUT, "src")
os.makedirs(tmp, exist_ok=True)
# A grid: 1100x600 is 3x2 tiles of 512.
png(f"{tmp}/grid.png", 1100, 600, lambda x, y: bytes(quad(1100, 600, x, y)), 2)
run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/grid.png", "--out", f"{OUT}/grid.heic")
# Each orientation, on a picture of one tile (96x64) and on the grid (6).
png(f"{tmp}/small.png", 96, 64, lambda x, y: bytes(quad(96, 64, x, y)), 2)
run("ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-i", f"{tmp}/small.png", "-q:v", "2", f"{tmp}/small.jpg")
run("ffmpeg", "-nostdin", "-loglevel", "error", "-y", "-i", f"{tmp}/grid.png", "-q:v", "2", f"{tmp}/grid.jpg")
for n in range(1, 9):
    j = f"{tmp}/o{n}.jpg"
    open(j, "wb").write(open(f"{tmp}/small.jpg", "rb").read())
    with_orientation(j, n)
    run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", j, "--out", f"{OUT}/o{n}.heic")
j = f"{tmp}/grid-o6.jpg"
open(j, "wb").write(open(f"{tmp}/grid.jpg", "rb").read())
with_orientation(j, 6)
run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", j, "--out", f"{OUT}/grid-o6.heic")
# Alpha: the quadrants opaque, half, a quarter and clear.
alphas = [255, 128, 64, 0]
png(f"{tmp}/alpha.png", 600, 100, lambda x, y: bytes(quad(600, 100, x, y)) + bytes([alphas[(1 if x >= 300 else 0) + (2 if y >= 50 else 0)]]), 6)
run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/alpha.png", "--out", f"{OUT}/alpha.heic")
# 10 bits, from 16 bits.
png(f"{tmp}/ten.png", 96, 64, lambda x, y: b"".join(struct.pack(">H", c * 257) for c in quad(96, 64, x, y)), "rgb16")
run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/ten.png", "--out", f"{OUT}/ten.heic")
png(f"{tmp}/ten-grid.png", 1100, 600, lambda x, y: b"".join(struct.pack(">H", c * 257) for c in quad(1100, 600, x, y)), "rgb16")
run("sips", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/ten-grid.png", "--out", f"{OUT}/ten-grid.heic")
# Display P3: the values converted by sips into P3 as the profile made here states it, which is
# embedded.
open(f"{tmp}/p3.icc", "wb").write(display_p3())
run("sips", "-m", f"{tmp}/p3.icc", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/small.png", "--out", f"{OUT}/p3.heic")
# Grey: the values kept, stated linear by the profile made here.
png(f"{tmp}/grey.png", 96, 64, lambda x, y: bytes([[60, 120, 180, 240][(1 if x >= 48 else 0) + (2 if y >= 32 else 0)]]), 0)
grey = grey_linear()
open(f"{tmp}/grey.icc", "wb").write(grey)
run("sips", "--embedProfile", f"{tmp}/grey.icc", "-s", "format", "heic", "-s", "formatOptions", "40", f"{tmp}/grey.png", "--out", f"{OUT}/grey.heic")
# The JPEG without what sips adds (EXIF, Photoshop data, its profile), with the profile made here.
run("sips", "-s", "format", "jpeg", "-s", "formatOptions", "90", f"{tmp}/grey.png", "--out", f"{tmp}/grey.jpg")
d = without(open(f"{tmp}/grey.jpg", "rb").read(), (0xE1, 0xE2, 0xED))
app2 = b"ICC_PROFILE\0\x01\x01" + grey
at = 4 + int.from_bytes(d[4:6], "big") if d[2:4] == b"\xff\xe0" else 2  # after JFIF's APP0
open(f"{OUT}/grey.jpg", "wb").write(d[:at] + b"\xff\xe2" + struct.pack(">H", len(app2) + 2) + app2 + d[at:])
# CMYK: a JPEG of four components; its profile and other metadata left out.
run("sips", "-m", "/System/Library/ColorSync/Profiles/Generic CMYK Profile.icc", "-s", "format", "jpeg", "-s", "formatOptions", "40", f"{tmp}/small.png", "--out", f"{tmp}/cmyk.jpg")
open(f"{OUT}/cmyk.jpg", "wb").write(without(open(f"{tmp}/cmyk.jpg", "rb").read(), (0xE1, 0xE2, 0xED)))
