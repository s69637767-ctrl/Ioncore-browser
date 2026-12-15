struct PageRect {
    rect: vec4<f32>,
};

@group(0) @binding(0) var<uniform> page_rect: PageRect;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOutput {
    // Generate a fullscreen triangle without function-local arrays/structs:
    // Naga 28 decorates those with layouts rejected by SPIR-V validation.
    let p = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u)) * 2.0 - vec2<f32>(1.0);
    let rect = page_rect.rect;
    let unit = p * 0.5 + vec2<f32>(0.5);
    let mapped = vec2<f32>(rect.x, rect.y) + unit * vec2<f32>(rect.z - rect.x, rect.w - rect.y);
    return VertexOutput(
        vec4<f32>(mapped, 0.0, 1.0),
        vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5)
    );
}

@group(1) @binding(0) var page: texture_2d<f32>;

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(page));
    let pixel = clamp(vec2<i32>(input.uv * vec2<f32>(size)), vec2<i32>(0), size - vec2<i32>(1));
    return textureLoad(page, pixel, 0);
}
