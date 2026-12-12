"""The GPUI shaders fxc compiled, taken from a Windows build of Prostor, for building on Linux.

GPUI's Windows renderer embeds its shaders as DXBC that fxc.exe (Windows SDK) makes at build time;
a cross build on Linux has no fxc. This reads the DXBC blobs out of a prostor.exe built on Windows
from the same `third_party/gpui-pre-windows/src/shaders.hlsl`, tells each one by what it reads
and writes (its resource bindings and signatures, not its place in the file: the linker orders
them as it likes, and keeps one copy of identical ones), and writes the `shaders_bytes.rs` the
renderer includes. Build with it:

    python3 -I tools/shaders-from-exe.py prostor.exe shaders_bytes.rs
    GPUI_SHADERS_BYTES=$PWD/shaders_bytes.rs cargo build --release --target x86_64-pc-windows-gnu ...

Check first that shaders.hlsl hasn't changed since the exe was built.
"""

import re
import struct
import sys


def chunks(blob):
    count = struct.unpack_from("<I", blob, 28)[0]
    out = {}
    for i in range(count):
        at = struct.unpack_from("<I", blob, 32 + 4 * i)[0]
        size = struct.unpack_from("<I", blob, at + 4)[0]
        out[blob[at : at + 4].decode("ascii", "replace")] = blob[at + 8 : at + 8 + size]
    return out


def text(data, at):
    return data[at : data.index(b"\0", at)].decode("ascii")


def bindings(rdef):
    _, _, count, at = struct.unpack_from("<4I", rdef, 0)
    return {text(rdef, struct.unpack_from("<I", rdef, at + 32 * i)[0]) for i in range(count)}


def outputs(c):
    sig = c.get("OSGN", b"")
    count = struct.unpack_from("<I", sig, 0)[0] if sig else 0
    return [text(sig, struct.unpack_from("<I", sig, 8 + 24 * i)[0]) for i in range(count)]


def stage(c):
    code = c.get("SHDR") or c.get("SHEX")
    return {0: "fragment", 1: "vertex"}.get(struct.unpack_from("<I", code, 0)[0] >> 16)


def blobs(exe):
    for m in re.finditer(b"DXBC", exe):
        at = m.start()
        if at + 32 > len(exe):
            continue
        total, count = struct.unpack_from("<2I", exe, at + 24)
        if 32 < total < 1 << 20 and 0 < count < 32:
            blob = exe[at : at + total]
            c = chunks(blob)
            if "RDEF" in c and stage(c):
                yield blob, c


def name(c):
    """The module a blob is the vertex or fragment shader of (`shaders.hlsl`)."""
    binds, kind, out = bindings(c["RDEF"]), stage(c), outputs(c)
    if "quads" in binds:
        if kind == "vertex":
            return "OPAQUE_QUAD" if out == ["SV_Position", "COLOR"] else "QUAD"
        return "QUAD"
    if kind == "fragment" and not binds and out == ["SV_Target"]:
        return "OPAQUE_QUAD"
    for buffer, module in [
        ("shadows", "SHADOW"),
        ("underlines", "UNDERLINE"),
        ("path_tiles", "PATH_TILE"),
        ("mono_sprites", "MONOCHROME_SPRITE"),
        ("poly_sprites", "POLYCHROME_SPRITE"),
    ]:
        if buffer in binds:
            return module
    if kind == "fragment" and "t_sprite" in binds:
        # Subpixel text writes two targets (dual-source blending), monochrome one.
        return "SUBPIXEL_SPRITE" if len(out) == 2 else "MONOCHROME_SPRITE"
    return None


def main(exe_path, out_path):
    found = {}
    for blob, c in blobs(open(exe_path, "rb").read()):
        module = name(c)
        if module is None:
            continue
        key = f"{module}_{stage(c).upper()}_BYTES"
        if key in found and found[key] != blob:
            sys.exit(f"two different shaders for {key}")
        found[key] = blob
    # The subpixel sprite's vertex shader is the monochrome one's (one copy in the exe).
    if "MONOCHROME_SPRITE_VERTEX_BYTES" in found:
        found.setdefault("SUBPIXEL_SPRITE_VERTEX_BYTES", found["MONOCHROME_SPRITE_VERTEX_BYTES"])
    modules = ["QUAD", "OPAQUE_QUAD", "SHADOW", "PATH_TILE", "UNDERLINE", "MONOCHROME_SPRITE",
               "SUBPIXEL_SPRITE", "POLYCHROME_SPRITE"]
    wanted = [f"{m}_{s}_BYTES" for m in modules for s in ("VERTEX", "FRAGMENT")]
    missing = [k for k in wanted if k not in found]
    if missing:
        sys.exit(f"not found in the exe: {', '.join(missing)}")
    with open(out_path, "w", encoding="ascii") as out:
        for key in wanted:
            out.write(f"const {key}: &[u8] = &[{', '.join(map(str, found[key]))}];\n")
    print(f"{len(wanted)} shaders written to {out_path}")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: shaders-from-exe.py <prostor.exe built on Windows> <shaders_bytes.rs>")
    main(sys.argv[1], sys.argv[2])
