// Trajectory tube shader with emissive bloom for bright segments and alpha fade for dim segments.
// Vertex alpha carries the along-length lerp factor t (0..1) and vertex rgb a per-vertex
// amplitude; the front/back/exposure uniforms turn these into the final brightness, so
// brightness can change live without rebuilding the mesh.
// Near-fade is applied per-fragment for smooth fade at close range.

#import bevy_pbr::{
    mesh_functions,
    mesh_view_bindings::view,
    view_transformations::position_world_to_clip,
}

// Vertex input - matches Bevy's standard mesh vertex layout
struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(5) color: vec4<f32>,
}

// Vertex output / Fragment input
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) distance_dim: f32,
    // Render units from the start of the path, as whole steps (x) and the rest (y). The
    // sum does not fit one f32 on a long path seen from close in. Only dashed materials
    // read these.
    @location(3) path_distance: vec2<f32>,
    // A power of two, the same at every vertex of a mesh.
    @location(4) @interpolate(flat) path_step: f32,
    @location(5) color: vec4<f32>,
}

// Material uniforms - must match TrajectoryMaterial struct field order
struct TrajectoryMaterialUniform {
    base_color: vec4<f32>,
    brightness_threshold: f32,
    emission_strength: f32,
    base_tube_radius: f32,
    target_tube_radius: f32,
    dynamic_thickness: f32,
    front: f32,
    back: f32,
    exposure: f32,
    glow_gain: f32,
    phase_now: f32,
    phase_wrap: f32,
    distance_dim: f32,
    near_fade_distance: f32,
    min_angular_radius: f32,
    dash_period: f32,
    dash_fill: f32,
}

// Distance (bevy meters) at/below which trajectories are at full brightness, and the
// falloff past it. These live here rather than on the CPU: baking dimming into vertices
// meant every camera move rebuilt the mesh.
const DISTANCE_DIM_REF: f32 = 5.0;
const DISTANCE_DIM_POWER: f32 = 0.4;
const DISTANCE_DIM_MIN: f32 = 0.01;

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> material: TrajectoryMaterialUniform;

@vertex
fn vertex(vertex: Vertex) -> VertexOutput {
    var out: VertexOutput;
    
    // Get the model matrix for this instance
    var world_from_local = mesh_functions::get_world_from_local(vertex.instance_index);

    // Base world position for per-vertex distance-to-origin thickness scaling.
    let base_world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4(vertex.position, 1.0));
    let distance_from_origin = length(base_world_position.xyz);

    // Match CPU thickness curve: power-law with angular floor and hard clamps.
    let min_tube_radius = 0.000005;
    let max_tube_radius = 1000.0;
    let reference_distance = 10.0;
    let radius_scale_power = 0.75;
    let scale_factor = pow(max(distance_from_origin, 0.000001) / reference_distance, radius_scale_power);
    let dynamic_radius = clamp(
        max(material.base_tube_radius * scale_factor, material.min_angular_radius * distance_from_origin),
        min_tube_radius,
        max_tube_radius
    );

    let desired_radius = select(
        material.target_tube_radius,
        dynamic_radius,
        material.dynamic_thickness > 0.5
    );

    // Displace vertex along tube normal to adjust thickness without mesh rebuild.
    let radius_delta = desired_radius - material.base_tube_radius;
    let displaced_position = vertex.position + vertex.normal * radius_delta;
    
    // Transform position to world space
    out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4(displaced_position, 1.0));
    
    // Transform to clip space
    out.clip_position = position_world_to_clip(out.world_position.xyz);
    
    // Transform normal to world space
    out.world_normal = mesh_functions::mesh_normal_local_to_world(vertex.normal, vertex.instance_index);
    
    // Distance dimming, from the same range the thickness curve above already measured.
    // This used to be baked into vertex rgb on the CPU, which meant every camera move
    // rebuilt the mesh.
    out.distance_dim = select(
        1.0,
        max(pow(DISTANCE_DIM_REF / max(distance_from_origin, 0.000001), DISTANCE_DIM_POWER), DISTANCE_DIM_MIN),
        distance_from_origin > DISTANCE_DIM_REF
    );

    // Pass through vertex color (contains brightness or phase in alpha)
    out.color = vertex.color;
    out.path_distance = vertex.color.rg;
    out.path_step = vertex.color.b;
    
    return out;
}

// How much of a pixel `footprint` wide, in periods, is lit at `along` periods down the path.
// Each period is lit from its start for `dash_fill` of its length.
fn dash_coverage(along: f32, footprint: f32) -> f32 {
    let half_lit = 0.5 * material.dash_fill;
    let from_dash_center = abs(fract(along - half_lit + 0.5) - 0.5);
    return clamp((half_lit - from_dash_center) / max(footprint, 1e-6) + 0.5, 0.0, 1.0);
}

// Dashes and dots that hold their size on screen. The wanted period is `dash_period` times
// the range to the camera. Used directly, the period would change along the path and with
// every camera move, and the marks would smear and slide. The period is instead rounded
// down to a power of two, per fragment: marks stay fixed to the path while the range stays
// within one octave, and a period on screen is between half and all of `dash_period`.
// Crossing into the next octave doubles the period, so over the top quarter of each octave
// the two patterns are blended and neighboring marks merge or split. That is visible while
// zooming, and as a step in spacing along a path that recedes. Marks also shorten where
// the path runs toward or away from the camera.
fn dash_alpha(in: VertexOutput, path_per_pixel: f32, range: f32) -> f32 {
    let wanted = log2(max(material.dash_period * range, 1e-30));
    let octave = floor(wanted);
    let period = exp2(octave);
    return mix(
        dash_coverage(periods_along(in, period), path_per_pixel / period),
        dash_coverage(periods_along(in, 2.0 * period), 0.5 * path_per_pixel / period),
        smoothstep(0.75, 1.0, wanted - octave)
    );
}

// Path distance in periods, right in its fractional part. The whole steps are a multiple
// of any period that is no longer than the step, since both are powers of two, so they
// are left out: added in, they would round the rest away.
fn periods_along(in: VertexOutput, period: f32) -> f32 {
    let whole_steps = select(in.path_distance.x, 0.0, period <= in.path_step);
    return (whole_steps + in.path_distance.y) / period;
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    // A derivative has to be taken before any branch.
    // Whole steps are constant across a triangle, so the rest has the path's derivative.
    let path_per_pixel = fwidth(in.path_distance.y);
    let dist_to_camera = length(in.world_position.xyz - view.world_position.xyz);
    var cut = 1.0;
    if material.dash_period > 0.0 {
        cut = dash_alpha(in, path_per_pixel, dist_to_camera);
        if cut <= 0.0 {
            discard;
        }
    }

    // Vertex color carries two per-vertex factors:
    //   alpha = along-length lerp factor t (0..1), or a static phase when phase_wrap is set
    //   r     = per-vertex amplitude; superseded by the shader's own dimming when
    //           distance_dim is set. 1.0 = no attenuation
    //   r,g,b = when dash_period is set, distance along the path in render units instead:
    //           whole steps, the rest, and the step
    // Final brightness lerps front->back by t, scaled by amplitude and exposure.
    // Markers bake a final brightness into alpha and use the identity range
    // (front=0, back=1, exposure=0), so mix(0, 1, alpha) == alpha leaves them unchanged.
    // Vertex alpha is either `t` itself or a static along-orbit phase; `phase_wrap` says
    // which. Deriving `t` per fragment is also what puts the dark->bright seam exactly at
    // the body, with no help from the geometry.
    let t = select(in.color.a, fract(in.color.a - material.phase_now), material.phase_wrap > 0.5);
    let amp = select(in.color.r, in.distance_dim, material.distance_dim > 0.5);
    var brightness = mix(material.front, material.back, t) * amp * pow(2.0, -material.exposure) * material.glow_gain;

    // Per-fragment near-fade: smooth fade by distance² below the material's distance.
    if dist_to_camera < material.near_fade_distance {
        let near_fade = dist_to_camera / material.near_fade_distance;
        brightness = brightness * near_fade * near_fade;
    }

    // Base hue comes from the material; rgb is repurposed as amplitude above.
    let base = material.base_color.rgb;
    
    // Above threshold: emit HDR values that trigger Bloom
    // Below threshold: fade alpha toward 0 for transparency
    if brightness > material.brightness_threshold {
        // Normalize brightness above threshold to 0..1 range for emission scaling
        let normalized = (brightness - material.brightness_threshold) / (1.0 - material.brightness_threshold);
        let emission = base * (1.0 + normalized * material.emission_strength);
        return vec4(emission, cut);
    } else {
        // Fade alpha based on how far below threshold
        let alpha = brightness / material.brightness_threshold;
        return vec4(base, alpha * cut);
    }
}
