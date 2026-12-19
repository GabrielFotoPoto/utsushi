// P010 -> RGB (BT.709, plage limitee).
// Y = plan 0 (R16Unorm), CbCr = plan 1 (Rg16Unorm).
// En P010, les 10 bits utiles sont dans les 10 bits de poids fort du u16 (0..65472).
// R16Unorm/Rg16Unorm divise par 65535 : mise a l'echelle 65535.0 / 65472.0 pour retrouver [0, 1] sur 10 bits.
struct Params {
    kr: f32,
    kb: f32,
    full: f32,
    pad: f32,
}

@group(0) @binding(0) var ty: texture_2d<f32>;
@group(0) @binding(1) var tc: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var<uniform> p: Params;

struct V {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: V;
    o.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    let scale = 65535.0 / 65472.0;
    let y = textureSample(ty, smp, v.uv).r * scale;
    let c = textureSample(tc, smp, v.uv).rg * scale;
    var yy = y;
    var cc = c - vec2<f32>(512.0 / 1023.0);
    if (p.full < 0.5) {
        yy = (y * 1023.0 - 64.0) / 876.0;
        cc = (c * 1023.0 - 512.0) / 896.0;
    }
    let r = yy + 2.0 * (1.0 - p.kr) * cc.y;
    let b = yy + 2.0 * (1.0 - p.kb) * cc.x;
    let g = (yy - p.kr * r - p.kb * b) / (1.0 - p.kr - p.kb);
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
