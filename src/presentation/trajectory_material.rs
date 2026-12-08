//! Custom material for trajectory tube rendering with emissive bloom and alpha fade.

use bevy::prelude::*;
use bevy::render::render_resource::AsBindGroup;
use bevy::shader::ShaderRef;

/// Canonical tube radius baked into trajectory tube meshes.
pub const TRAJECTORY_BASE_TUBE_RADIUS: f32 = 0.05;

/// Custom material for trajectory tubes.
/// 
/// Brightness is encoded in vertex color alpha. The shader outputs:
/// - HDR emissive values (> 1.0) for bright segments, triggering Bloom
/// - Alpha-blended output for dim segments, producing a fade effect
#[derive(Asset, AsBindGroup, TypePath, Debug, Clone)]
pub struct TrajectoryMaterial {
    /// Base color multiplied with vertex color RGB
    #[uniform(0)]
    pub base_color: LinearRgba,
    
    /// Brightness threshold: above this, emit HDR; below, fade alpha
    #[uniform(0)]
    pub brightness_threshold: f32,
    
    /// Emission multiplier for bright segments (controls bloom intensity)
    #[uniform(0)]
    pub emission_strength: f32,

    /// Canonical tube radius baked into mesh vertices.
    #[uniform(0)]
    pub base_tube_radius: f32,

    /// Desired tube radius for this frame (shader displaces vertices along normals).
    #[uniform(0)]
    pub target_tube_radius: f32,

    /// When > 0.5, trajectory vertex shader computes tube thickness from each
    /// vertex's world-space distance to the origin.
    #[uniform(0)]
    pub dynamic_thickness: f32,

    /// Brightness (0..1) at the front/leading end of the trajectory.
    /// The shader lerps `front -> back` using the per-vertex factor in vertex alpha.
    /// Defaults to an identity range (0..1) so meshes that bake a final brightness
    /// into alpha (markers) render unchanged.
    #[uniform(0)]
    pub front: f32,

    /// Brightness (0..1) at the back/trailing end of the trajectory.
    #[uniform(0)]
    pub back: f32,

    /// Camera exposure; the shader multiplies brightness by 2^-exposure.
    /// Defaults to 0.0 (no adjustment) for meshes that pre-bake exposure.
    #[uniform(0)]
    pub exposure: f32,

    /// Whole-trajectory brightness multiplier (the Glow setting). 1.0 is the
    /// baseline; higher values drive overbright HDR/bloom. Defaults to 1.0.
    #[uniform(0)]
    pub glow_gain: f32,

    /// Where the body currently sits along its own sampled cycle, as a fraction in
    /// `0..1`. Only read when `phase_wrap` is set; updating it is how the bright hotspot
    /// tracks the body without touching a single vertex.
    #[uniform(0)]
    pub phase_now: f32,

    /// When > 0.5, vertex alpha is a *static* along-orbit phase and the shader derives
    /// `t` from it as `fract(phase - phase_now)`. When 0, vertex alpha is `t` itself —
    /// which is what open trajectories and markers bake.
    #[uniform(0)]
    pub phase_wrap: f32,

    /// When > 0.5, the shader computes distance dimming from each vertex's range to the
    /// camera. When 0, the per-vertex amplitude in vertex rgb is used unchanged, so
    /// markers stay at full brightness however far away they are.
    #[uniform(0)]
    pub distance_dim: f32,

    /// Render units. Brightness falls off by distance squared inside this range of the
    /// camera; zero turns the fade off.
    #[uniform(0)]
    pub near_fade_distance: f32,

    /// Floor on the dynamic tube radius, as a fraction of range. With a zero
    /// `base_tube_radius` it is the whole radius, so the tube holds one size on screen.
    #[uniform(0)]
    pub min_angular_radius: f32,

    /// Length of one dash and its gap as a fraction of range, at its longest: the shader
    /// lets it shrink to half of this before doubling it. Zero draws a solid tube. When
    /// set, vertex color must hold distance along the path in render units: whole steps of a
    /// power of two in red, the rest in green, the step in blue.
    #[uniform(0)]
    pub dash_period: f32,

    /// Fraction of each period that is drawn, `0..1`.
    #[uniform(0)]
    pub dash_fill: f32,

    /// Alpha blending mode
    pub alpha_mode: AlphaMode,
}

impl Default for TrajectoryMaterial {
    fn default() -> Self {
        Self {
            base_color: LinearRgba::new(0.12, 0.85, 0.45, 1.0), // VFD green with slight blue tint
            brightness_threshold: 0.3,
            emission_strength: 4.0,
            base_tube_radius: TRAJECTORY_BASE_TUBE_RADIUS,
            target_tube_radius: TRAJECTORY_BASE_TUBE_RADIUS,
            dynamic_thickness: 1.0,
            front: 0.0,
            back: 1.0,
            exposure: 0.0,
            glow_gain: 1.0,
            phase_now: 0.0,
            phase_wrap: 0.0,
            distance_dim: 0.0,
            near_fade_distance: 1.0,
            min_angular_radius: 0.0005,
            dash_period: 0.0,
            dash_fill: 1.0,
            alpha_mode: AlphaMode::Blend,
        }
    }
}

impl Material for TrajectoryMaterial {
    fn fragment_shader() -> ShaderRef {
        "shaders/trajectory.wgsl".into()
    }
    
    fn vertex_shader() -> ShaderRef {
        "shaders/trajectory.wgsl".into()
    }
    
    fn alpha_mode(&self) -> AlphaMode {
        self.alpha_mode
    }
}

/// Plugin that registers the TrajectoryMaterial with Bevy's rendering system.
pub struct TrajectoryMaterialPlugin;

impl Plugin for TrajectoryMaterialPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MaterialPlugin::<TrajectoryMaterial>::default());
    }
}
