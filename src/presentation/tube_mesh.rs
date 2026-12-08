//! The tube a path is drawn as: a ring of vertices about each point.

use std::f32::consts::PI;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy_mesh::{Indices, PrimitiveTopology, VertexAttributeValues};

/// Build an empty mesh that still declares the vertex layout required by
/// `trajectory.wgsl` (position, normal, color). This prevents pipeline
/// specialization failures when a placeholder mesh is used.
pub(super) fn empty_trajectory_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, Vec::<[f32; 3]>::new());
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, Vec::<[f32; 3]>::new());
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_COLOR,
        VertexAttributeValues::Float32x4(Vec::new()),
    );
    mesh.insert_indices(Indices::U32(Vec::new()));
    mesh
}

/// Generate a tube mesh from a list of points with associated brightness and radius values.
/// Each point becomes a ring of vertices; adjacent rings are connected with triangles.
/// Points are (position, t, amplitude, radius), where `t` is the along-length lerp
/// factor (baked into vertex alpha) and `amplitude` is a per-vertex brightness scale
/// such as distance dimming (baked into vertex rgb). The shader turns these into the
/// final brightness using the material's front/back/exposure uniforms.
/// `plane_normal` is the normal of the plane the curve lies in, if it lies in one. Passing
/// it is what keeps the tube from pinching; see [`ring_basis`].
pub fn generate_tube_mesh(
    points: &[(Vec3, f32, f32, f32)],
    sides: u32,
    plane_normal: Option<Vec3>,
) -> Mesh {
    if points.len() < 2 {
        return empty_trajectory_mesh();
    }
    
    let ring_count = points.len();

    // A closed orbit is sampled at both ends of its period, so the last point sits on the
    // first. Wrapping the tangent difference across that join gives those two rings the
    // same frame, and the tube meets itself instead of creasing at periapsis.
    let wraps = ring_count >= 3
        && (points[0].0 - points[ring_count - 1].0).length_squared()
            <= 1e-12 * points[0].0.length_squared().max(1.0);
    let verts_per_ring = sides as usize;
    let total_verts = ring_count * verts_per_ring;
    
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(total_verts);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(total_verts);
    let mut colors: Vec<[f32; 4]> = Vec::with_capacity(total_verts);
    let mut indices: Vec<u32> = Vec::with_capacity((ring_count - 1) * verts_per_ring * 6);
    
    for (ring_idx, (center, t, amplitude, radius)) in points.iter().enumerate() {
        // Compute tangent direction (forward along the tube)
        let tangent = if wraps {
            let previous = if ring_idx == 0 { ring_count - 2 } else { ring_idx - 1 };
            let next = if ring_idx == ring_count - 1 { 1 } else { ring_idx + 1 };
            (points[next].0 - points[previous].0).normalize_or_zero()
        } else if ring_idx == 0 {
            (points[1].0 - *center).normalize_or_zero()
        } else if ring_idx == ring_count - 1 {
            (*center - points[ring_idx - 1].0).normalize_or_zero()
        } else {
            (points[ring_idx + 1].0 - points[ring_idx - 1].0).normalize_or_zero()
        };
        
        // Find perpendicular vectors to form the ring plane
        let (perp1, perp2) = ring_basis(tangent, plane_normal);
        
        // Generate ring vertices with per-point radius
        for i in 0..sides {
            let angle = (i as f32 / sides as f32) * 2.0 * PI;
            let (sin_a, cos_a) = angle.sin_cos();
            
            // Position on the ring using this point's radius
            let offset = perp1 * cos_a * *radius + perp2 * sin_a * *radius;
            let pos = *center + offset;
            positions.push([pos.x, pos.y, pos.z]);
            
            // Normal points outward from tube center
            let normal = offset.normalize_or_zero();
            normals.push([normal.x, normal.y, normal.z]);
            
            // RGB carries the per-vertex amplitude (distance dimming); alpha carries the
            // along-length lerp factor t. The shader combines these with the material's
            // front/back/exposure uniforms to produce the final brightness.
            colors.push([*amplitude, *amplitude, *amplitude, *t]);
        }
        
        // Generate triangles connecting this ring to the next
        if ring_idx < ring_count - 1 {
            let base = (ring_idx * verts_per_ring) as u32;
            let next_base = ((ring_idx + 1) * verts_per_ring) as u32;
            
            for i in 0..sides {
                let i_next = (i + 1) % sides;
                
                // Two triangles per quad
                // Triangle 1
                indices.push(base + i);
                indices.push(next_base + i);
                indices.push(base + i_next);
                
                // Triangle 2
                indices.push(base + i_next);
                indices.push(next_base + i);
                indices.push(next_base + i_next);
            }
        }
    }
    
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD);
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, VertexAttributeValues::Float32x4(colors));
    mesh.insert_indices(Indices::U32(indices));
    
    mesh
}

/// Find two perpendicular vectors to form a plane orthogonal to the given direction.
/// The orthonormal pair spanning one ring of a tube.
///
/// For a curve that lies in a known plane — every Keplerian orbit does, in perifocal
/// space — the plane's normal anchors the frame: `perp1` stays in the plane and `perp2`
/// along the normal, so consecutive rings agree and the frame returns to itself around a
/// closed orbit.
///
/// Without that anchor the frame comes from [`perpendicular_vectors`], which picks
/// whichever axis is least parallel to the tangent. That both drifts continuously along
/// the tube and jumps outright when the choice of axis flips, which on an ellipse happens
/// several times per revolution — the visible kink where a ring's vertices suddenly
/// reorder.
pub(super) fn ring_basis(tangent: Vec3, plane_normal: Option<Vec3>) -> (Vec3, Vec3) {
    if let Some(normal) = plane_normal {
        let perp1 = tangent.cross(normal);
        // Degenerate only if the tangent left the plane, which a planar curve's cannot.
        if perp1.length_squared() > 1e-12 {
            let perp1 = perp1.normalize();
            // Same handedness as the fallback below, so winding and outward normals are
            // unchanged.
            return (perp1, tangent.cross(perp1).normalize_or_zero());
        }
    }
    perpendicular_vectors(tangent)
}

fn perpendicular_vectors(dir: Vec3) -> (Vec3, Vec3) {
    // Choose a vector that's not parallel to dir
    let not_parallel = if dir.x.abs() < 0.9 {
        Vec3::X
    } else {
        Vec3::Y
    };
    
    let perp1 = dir.cross(not_parallel).normalize_or_zero();
    let perp2 = dir.cross(perp1).normalize_or_zero();
    
    (perp1, perp2)
}
