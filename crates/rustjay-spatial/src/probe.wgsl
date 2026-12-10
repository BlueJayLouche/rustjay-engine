struct FieldParams {
    time: f32,
    opacity: f32,
    replace: f32,
    additive: f32,
    crop: vec4<f32>,
    // x: 0 flat front projection, 1 through clip_from_world, 2 dark.
    projector: vec4<f32>,
    clip_from_world: mat4x4<f32>,
}

@group(0) @binding(0) var<storage, read> positions: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> colors: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> params: FieldParams;
@group(0) @binding(3) var projected_texture: texture_2d<f32>;
@group(0) @binding(4) var projected_sampler: sampler;

fn contribute(index: u32, sample: vec4<f32>) {
    let value = vec4<f32>(sample.rgb * params.opacity, sample.a * params.opacity);
    if params.replace > 0.5 {
        colors[index] = value;
    } else if params.additive > 0.5 {
        colors[index] = colors[index] + value;
    } else {
        let previous = colors[index];
        colors[index] = vec4<f32>(
            value.rgb * value.a + previous.rgb * (1.0 - value.a),
            value.a + previous.a * (1.0 - value.a)
        );
    }
}

@compute @workgroup_size(64)
fn radial_pulse(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = id.x;
    if index >= arrayLength(&positions) {
        return;
    }
    let distance = length(positions[index].xyz);
    let wave = 0.5 + 0.5 * cos(distance * 4.0 - params.time * 3.0);
    contribute(index, vec4<f32>(0.1 + 0.9 * wave, 0.05 + 0.25 * wave, 0.8 - 0.5 * wave, 1.0));
}

@compute @workgroup_size(64)
fn noise_field(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = id.x;
    if index >= arrayLength(&positions) {
        return;
    }
    let p = positions[index].xyz;
    let field = 0.5 + 0.5 * sin(p.x * 1.7 + params.time) * sin(p.y * 2.1 - params.time * 0.7) * sin(p.z * 1.3 + params.time * 0.4);
    contribute(index, vec4<f32>(0.0, 0.35 * field, 0.25 * field, 0.65));
}

@compute @workgroup_size(64)
fn projected_input(@builtin(global_invocation_id) id: vec3<u32>) {
    let index = id.x;
    if index >= arrayLength(&positions) {
        return;
    }
    let p = positions[index].xyz;
    if params.projector.x > 1.5 {
        contribute(index, vec4<f32>(0.0));
        return;
    }
    var uv = mix(params.crop.xy, params.crop.zw, vec2<f32>(p.x / 16.0 + 0.5, 0.5 - p.y / 16.0));
    if params.projector.x > 0.5 {
        // A virtual projector: only probes inside its frustum take its picture.
        let clip = params.clip_from_world * vec4<f32>(p, 1.0);
        if clip.w <= 0.0 {
            return;
        }
        let ndc = clip.xy / clip.w;
        if abs(ndc.x) > 1.0 || abs(ndc.y) > 1.0 {
            return;
        }
        uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    }
    let sample = textureSampleLevel(projected_texture, projected_sampler, uv, 0.0);
    contribute(index, sample);
}
