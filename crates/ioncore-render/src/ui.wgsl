struct SolidVertex {
    @location(0) pos: vec2<f32>,
    @location(1) color: vec4<f32>,
    // Rect in framebuffer pixels: center.xy, half size.xy.
    @location(2) rect: vec4<f32>,
    // x = corner radius in pixels, y unused.
    @location(3) params: vec2<f32>,
};

struct SolidOut {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) rect: vec4<f32>,
    @location(2) params: vec2<f32>,
};

@vertex
fn vs_solid(input: SolidVertex) -> SolidOut {
    var out: SolidOut;
    out.position = vec4<f32>(input.pos, 0.0, 1.0);
    out.color = input.color;
    out.rect = input.rect;
    out.params = input.params;
    return out;
}

@fragment
fn fs_solid(input: SolidOut) -> @location(0) vec4<f32> {
    let radius = max(input.params.x, 0.0);
    let p = input.position.xy - input.rect.xy;
    let q = abs(p) - input.rect.zw + vec2<f32>(radius);
    let outside = length(max(q, vec2<f32>(0.0)));
    let inside = min(max(q.x, q.y), 0.0);
    let dist = outside + inside - radius;
    let aa = max(fwidth(dist), 0.75);
    let coverage = 1.0 - smoothstep(-aa, aa, dist);
    let alpha = input.color.a * coverage;
    return vec4<f32>(input.color.rgb * alpha, alpha);
}

struct TextVertex {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
};

struct TextOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@group(0) @binding(0) var atlas: texture_2d<f32>;
@group(0) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_text(input: TextVertex) -> TextOut {
    var out: TextOut;
    out.position = vec4<f32>(input.pos, 0.0, 1.0);
    out.uv = input.uv;
    out.color = input.color;
    return out;
}

@fragment
fn fs_text(input: TextOut) -> @location(0) vec4<f32> {
    let coverage = textureSample(atlas, atlas_sampler, input.uv).r * input.color.a;
    return vec4<f32>(input.color.rgb * coverage, coverage);
}
