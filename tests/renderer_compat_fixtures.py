#!/usr/bin/env python3
"""Generate local, synthetic linux-wallpaperengine scene probes without running them."""

import argparse
import json
import struct
from pathlib import Path

WIDTH, HEIGHT = 640, 480
CAMERA = {"center": "0 0 0", "eye": "0 0 1", "up": "0 1 0"}
GENERAL = {
    "orthogonalprojection": {"width": WIDTH, "height": HEIGHT},
    "clearcolor": "0.125 0.1875 0.25",
}
VERTEX = """attribute vec3 a_Position;
attribute vec2 a_TexCoord;
uniform mat4 g_ModelViewProjectionMatrix;
varying vec2 v_TexCoord;
void main() {
    v_TexCoord = a_TexCoord;
    gl_Position = g_ModelViewProjectionMatrix * vec4(a_Position, 1.0);
}
"""
SOLID = """void main() { gl_FragColor = vec4(0.9, 0.65, 0.2, 1.0); }
"""
COPY = """varying vec2 v_TexCoord;
uniform sampler2D g_Texture0;
void main() { gl_FragColor = texSample2D(g_Texture0, v_TexCoord); }
"""
TINT = """varying vec2 v_TexCoord;
uniform sampler2D g_Texture0;
void main() {
    vec4 base = texSample2D(g_Texture0, v_TexCoord);
    gl_FragColor = vec4(base.bgr, base.a);
}
"""
SPECTRUM = """uniform float g_AudioSpectrum16Left[16];
uniform float g_AudioSpectrum16Right[16];
void main() {
    float left = 0.0, right = 0.0;
    for (int i = 0; i < 16; ++i) {
        left = max(left, g_AudioSpectrum16Left[i]);
        right = max(right, g_AudioSpectrum16Right[i]);
    }
    gl_FragColor = vec4(clamp(left * 5.0, 0.0, 1.0),
                        clamp(right * 5.0, 0.0, 1.0), 0.25, 1.0);
}
"""
POINTER_SCRIPT = """'use strict';
console.log('PROBE pointer module loaded');
let first = true;
let previous;
export function update(value) {
    if (first) console.log('PROBE pointer update called');
    first = false;
    const point = input.cursorScreenPosition;
    const sample = point.x.toFixed(3) + ',' + point.y.toFixed(3) + ',' + input.cursorLeftDown;
    if (sample !== previous) console.log('PROBE input ' + sample);
    previous = sample;
    return value;
}
export function cursorDown() { console.log('PROBE cursorDown'); }
export function cursorUp() { console.log('PROBE cursorUp'); }
export function cursorClick() { console.log('PROBE cursorClick'); }
export function cursorMove() { console.log('PROBE cursorMove'); }
"""
EFFECT_SCRIPT = """'use strict';
let count = 0;
export function update(value) {
    ++count;
    if (count === 60) console.log('PROBE effect visible=false');
    return count < 60;
}
"""
VECTOR_SCRIPT = """'use strict';
const point = input.cursorWorldPosition;
console.log('PROBE Vec3 x=' + point.x);
try {
    console.log('PROBE Vec3 add x=' + point.add(1).x);
} catch (error) {
    console.log('PROBE Vec3 add failed: ' + error);
}
"""
TEXT_SCRIPT = """'use strict';
let count = 0;
export function update(value) {
    if (count++ === 0) console.log('PROBE text update called');
    return 'SceneScript updates';
}
"""
PARTICLE_VERTEX = """attribute vec3 a_Position;
attribute vec4 a_TexCoordVec4;
uniform mat4 g_ModelViewProjectionMatrix;
void main() {
    vec2 corner = (a_TexCoordVec4.xy - vec2(0.5)) * a_TexCoordVec4.w;
    gl_Position = g_ModelViewProjectionMatrix * vec4(a_Position + vec3(corner, 0.0), 1.0);
}
"""


def write(root, name, content):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        path.write_bytes(content)
    else:
        path.write_text(content if isinstance(content, str) else json.dumps(content, indent=2) + "\n",
                        encoding="utf-8")


def scene(root, name, objects=(), *, audio=False):
    project = root / name
    write(project, "project.json", {
        "title": "Synthetic compatibility probe · " + name,
        "type": "scene", "file": "scene.json",
        "general": {"supportsaudioprocessing": audio},
    })
    write(project, "scene.json", {"camera": CAMERA, "general": GENERAL, "objects": list(objects)})
    return project


def material(project, name, fragment, *, textures=(), vertex=VERTEX):
    path = f"materials/{name}.json"
    write(project, path, {"passes": [{"shader": name, "textures": list(textures)}]})
    write(project, f"shaders/{name}.vert", vertex)
    write(project, f"shaders/{name}.frag", fragment)
    return path


def tile(**overrides):
    return {"id": 1, "name": "Test tile", "image": "models/tile.json",
            "origin": "320 240 0", "size": "240 160", **overrides}


def bind_script(value, source):
    return {"value": value, "script": source}


def solid_texture():
    # One uncompressed 2×2 RGBA mipmap in a TEXV0005/TEXB0001 container.
    header = b"TEXV0005\0TEXI0001\0" + struct.pack("<7I", 0, 0, 2, 2, 2, 2, 0)
    image = bytes((230, 166, 51, 255)) * 4
    return header + b"TEXB0001\0" + struct.pack("<5I", 1, 1, 2, 2, len(image)) + image


def effects(root):
    for name, visible in (
        ("effect-on", True), ("effect-off", False),
        ("effect-toggle", bind_script(True, EFFECT_SCRIPT)),
    ):
        project = scene(root, name, [tile(effects=[{"file": "effects/swap.json", "visible": visible}])])
        base = material(project, "base", COPY, textures=["square"])
        write(project, "materials/square.tex", solid_texture())
        write(project, "models/tile.json", {"material": base})
        effect = material(project, "swap", TINT)
        write(project, "effects/swap.json", {"name": "Swap red and blue", "passes": [{"material": effect}]})


def particles(root):
    for name, mode in (("vortex", 0), ("audio-vortex", 3)):
        definition = {
            "material": "materials/dot.json", "maxcount": 8,
            "emitter": [{"name": "sphererandom", "rate": 4, "distancemin": 0, "distancemax": 0}],
            "initializer": [
                {"name": "lifetimerandom", "min": 2, "max": 2},
                {"name": "sizerandom", "min": 12, "max": 12},
            ],
            "operator": [
                {"name": "movement"},
                {"name": "vortex", "axis": "0 0 1", "offset": "50 0 0",
                 "distanceinner": 100, "distanceouter": 110, "speedinner": 100,
                 "audioprocessingmode": mode, "audioprocessingbounds": "0 1"},
            ],
        }
        project = scene(root, name, [{
            "id": 1, "name": "Test dots", "origin": "320 240 0", "particle": "particles/dot.json",
        }], audio=True)
        write(project, "particles/dot.json", definition)
        material(project, "dot", SOLID, textures=["square"], vertex=PARTICLE_VERTEX)
        write(project, "materials/square.tex", solid_texture())


def generate(root):
    root.mkdir()
    (root / "assets").mkdir()
    scene(root, "baseline")
    for name, layer, fragment in (
        ("shader", tile(), SOLID),
        ("pointer", tile(alpha=bind_script(1.0, POINTER_SCRIPT)), SOLID),
        ("vector", tile(alpha=bind_script(1.0, VECTOR_SCRIPT)), SOLID),
        ("spectrum", tile(), SPECTRUM),
    ):
        project = scene(root, name, [layer], audio=name == "spectrum")
        write(project, "models/tile.json", {"material": material(project, "tile", fragment)})
    scene(root, "text", [{
        "id": 1, "name": "Script control", "origin": "320 240 0", "pointsize": 30.0,
        "text": bind_script("Initial text", TEXT_SCRIPT),
    }])
    effects(root)
    particles(root)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="new directory for the synthetic fixtures")
    generate(parser.parse_args().directory)
