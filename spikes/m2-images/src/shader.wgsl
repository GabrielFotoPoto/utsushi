// NV12 (deux plans importes de l'IOSurface : luminance R8, chrominance RG8) vers RGB, BT.601 plage video.
// La cible peut avoir une autre taille que la video (redimensionnement) : chaque pixel lit le texel correspondant.

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    // Triangle plein ecran.
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(luma));
    let texel = vec2<i32>(clamp(in.uv * size, vec2<f32>(0.0), size - 1.0));
    let y = textureLoad(luma, texel, 0).r;
    let c = textureLoad(chroma, texel / 2, 0).rg;
    let yy = (y * 255.0 - 16.0) / 219.0;
    let cb = (c.x * 255.0 - 128.0) / 224.0;
    let cr = (c.y * 255.0 - 128.0) / 224.0;
    let rgb = vec3<f32>(yy + 1.402 * cr, yy - 0.344136 * cb - 0.714136 * cr, yy + 1.772 * cb);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
