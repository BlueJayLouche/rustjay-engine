// A virtual projector's light, drawn additively over the set's meshes: its
// picture thrown through its frustum onto the faces turned towards it.
// ponytail: no occlusion; the beam passes through objects onto whatever is
// behind them. A depth pass from the projector when that matters.

struct Projector {
    clip_from_world: mat4x4<f32>,
    position: vec4<f32>,
    intensity: f32,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> projector: Projector;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var picture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var picture_sampler: sampler;

// Only what Bevy's mesh vertex stage always writes: world position (0) and
// normal (1).
@fragment
fn fragment(
    @location(0) world_position: vec4<f32>,
    @location(1) world_normal: vec3<f32>,
) -> @location(0) vec4<f32> {
    if projector.intensity <= 0.0 {
        discard;
    }
    let clip = projector.clip_from_world * vec4<f32>(world_position.xyz, 1.0);
    if clip.w <= 0.0 {
        discard;
    }
    let ndc = clip.xy / clip.w;
    if abs(ndc.x) > 1.0 || abs(ndc.y) > 1.0 {
        discard;
    }
    let facing = dot(normalize(world_normal), normalize(projector.position.xyz - world_position.xyz));
    if facing <= 0.0 {
        discard;
    }
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let rgb = textureSampleLevel(picture, picture_sampler, uv, 0.0).rgb;
    return vec4<f32>(rgb * facing * projector.intensity, 1.0);
}
