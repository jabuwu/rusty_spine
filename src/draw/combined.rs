use crate::{c::c_void, BlendMode, Skeleton, SkeletonClipping};

use super::{ColorSpace, CullDirection};

#[allow(unused_imports)]
use crate::{draw::SimpleDrawer, extension};

/// Floats needed for the four corners of a region attachment (`x`, `y` per corner).
const REGION_WORLD_VERTICES: usize = 8;

/// Renderables generated from [`CombinedDrawer::draw`].
#[derive(Debug)]
pub struct CombinedRenderable {
    /// A list of vertex attributes for a mesh.
    pub vertices: Vec<[f32; 2]>,
    /// A list of UV attributes for a mesh.
    pub uvs: Vec<[f32; 2]>,
    /// A list of color attributes for a mesh.
    pub colors: Vec<[f32; 4]>,
    /// A list of dark color attributes for a mesh.
    /// See the [Spine User Guide](http://en.esotericsoftware.com/spine-slots#Tint-black).
    pub dark_colors: Vec<[f32; 4]>,
    /// A list of indices for a mesh.
    pub indices: Vec<u16>,
    /// The blend mode to use when drawing this mesh.
    pub blend_mode: BlendMode,
    /// The attachment's renderer object as a raw pointer. Usually represents the texture created
    /// from [`extension::set_create_texture_cb`].
    pub attachment_renderer_object: Option<*const c_void>,
}

impl CombinedRenderable {
    fn empty() -> Self {
        Self {
            vertices: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            dark_colors: Vec::new(),
            indices: Vec::new(),
            blend_mode: BlendMode::Normal,
            attachment_renderer_object: None,
        }
    }

    fn clear(&mut self) {
        self.vertices.clear();
        self.uvs.clear();
        self.colors.clear();
        self.dark_colors.clear();
        self.indices.clear();
        self.blend_mode = BlendMode::Normal;
        self.attachment_renderer_object = None;
    }
}

/// A reusable buffer for [`CombinedDrawer::draw_into`].
///
/// Reuses renderable and scratch allocations across draws, so a per-frame draw loop performs
/// no heap allocation after warm-up.
#[derive(Debug, Default)]
pub struct CombinedDrawBuffer {
    renderables: Vec<CombinedRenderable>,
    spare: Vec<CombinedRenderable>,
    world_vertices: Vec<f32>,
}

impl CombinedDrawBuffer {
    /// Creates an empty buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The renderables produced by the last [`CombinedDrawer::draw_into`] call.
    #[must_use]
    pub fn renderables(&self) -> &[CombinedRenderable] {
        &self.renderables
    }
}

fn take_renderable(spare: &mut Vec<CombinedRenderable>) -> CombinedRenderable {
    spare
        .pop()
        .map_or_else(CombinedRenderable::empty, |mut renderable| {
            renderable.clear();
            renderable
        })
}

/// A combined drawer with a mesh combining optimization.
///
/// Assumes use of the default atlas attachment loader.
///
/// See [`CombinedDrawer::draw`] and [`CombinedDrawer::draw_into`]
pub struct CombinedDrawer {
    pub cull_direction: CullDirection,
    pub premultiplied_alpha: bool,
    pub color_space: ColorSpace,
}

impl CombinedDrawer {
    /// This function returns a list of [`CombinedRenderable`] structs containing all the necessary
    /// data to create and render meshes. Attachments are batched together into a single renderable
    /// so long as their blend mode or renderer object is not different from the previous
    /// attachment. If a [`SkeletonClipping`] is provided, meshes will be properly clipped. The
    /// renderables are expected to be rendered in the order provided with the first renderable
    /// being drawn behind all the others.
    ///
    /// This drawer can provide a significant performance advantage over the [`SimpleDrawer`] in
    /// most cases.
    ///
    /// # Panics
    ///
    /// Panics if not using the default attachment loader with valid atlas regions.
    pub fn draw(
        &self,
        skeleton: &mut Skeleton,
        clipper: Option<&mut SkeletonClipping>,
    ) -> Vec<CombinedRenderable> {
        let mut buffer = CombinedDrawBuffer::new();
        self.draw_into(skeleton, clipper, &mut buffer);
        buffer.renderables
    }

    /// Draws the skeleton into a reusable [`CombinedDrawBuffer`].
    ///
    /// Behaves like [`CombinedDrawer::draw`], but retains the buffer's renderable and scratch
    /// allocations between calls so repeated frames do not allocate. The returned slice is valid
    /// until the next call with the same buffer.
    ///
    /// # Panics
    ///
    /// Panics if not using the default attachment loader with valid atlas regions.
    pub fn draw_into<'a>(
        &self,
        skeleton: &mut Skeleton,
        mut clipper: Option<&mut SkeletonClipping>,
        buffer: &'a mut CombinedDrawBuffer,
    ) -> &'a [CombinedRenderable] {
        let CombinedDrawBuffer {
            renderables,
            spare,
            world_vertices,
        } = buffer;

        // Move the previous output into the spare pool, keeping every renderable's allocations
        // and their order so each batch reuses the same buffers next frame.
        spare.extend(renderables.drain(..).rev());
        if world_vertices.len() < REGION_WORLD_VERTICES {
            world_vertices.resize(REGION_WORLD_VERTICES, 0.);
        }
        let mut current = take_renderable(spare);
        let mut blend_mode = BlendMode::Normal;
        let mut attachment_renderer_object = None;
        let mut vertex_base: u16 = 0;
        let mut index_base: u16 = 0;
        for slot_index in 0..skeleton.slots_count() {
            let Some(slot) = skeleton.draw_order_at_index(slot_index) else {
                continue;
            };
            if !slot.bone().active() {
                if let Some(clipper) = clipper.as_deref_mut() {
                    clipper.clip_end(&slot);
                }
                continue;
            }

            if let Some(clipping_attachment) = slot.attachment().and_then(|a| a.as_clipping()) {
                if let Some(clipper) = clipper.as_deref_mut() {
                    clipper.clip_start(&slot, &clipping_attachment);
                }
                continue;
            } else if slot.attachment().and_then(|a| a.as_mesh()).is_none()
                && slot.attachment().and_then(|a| a.as_region()).is_none()
            {
                if let Some(clipper) = clipper.as_deref_mut() {
                    clipper.clip_end(&slot);
                }
                continue;
            }

            if let Some(mesh_attachment) = slot.attachment().and_then(|a| a.as_mesh()) {
                let world_len =
                    usize::try_from(mesh_attachment.world_vertices_length()).unwrap_or(0);
                if world_vertices.len() < world_len {
                    world_vertices.resize(world_len, 0.);
                }
                unsafe {
                    mesh_attachment.compute_world_vertices(
                        &slot,
                        0,
                        mesh_attachment.world_vertices_length(),
                        world_vertices,
                        0,
                        2,
                    );
                }
            } else if let Some(region_attachment) = slot.attachment().and_then(|a| a.as_region()) {
                unsafe {
                    region_attachment.compute_world_vertices(&slot, world_vertices, 0, 2);
                }
            }

            let next_blend_mode = slot.data().blend_mode();
            let next_attachment_renderer_object =
                slot.attachment().and_then(|a| a.as_mesh()).map_or_else(
                    || {
                        slot.attachment().and_then(|a| a.as_region()).map_or_else(
                            || {
                                unreachable!();
                            },
                            |region_attachment| {
                                let next_attachment_renderer_object = unsafe {
                                    region_attachment
                                        .renderer_object()
                                        .get_atlas_region()
                                        .unwrap()
                                        .page()
                                        .c_ptr_ref()
                                        .rendererObject
                                        .cast_const()
                                };
                                if next_attachment_renderer_object.is_null() {
                                    None
                                } else {
                                    Some(next_attachment_renderer_object)
                                }
                            },
                        )
                    },
                    |mesh_attachment| {
                        let next_attachment_renderer_object = unsafe {
                            mesh_attachment
                                .renderer_object()
                                .get_atlas_region()
                                .unwrap()
                                .page()
                                .c_ptr_ref()
                                .rendererObject
                                .cast_const()
                        };
                        if next_attachment_renderer_object.is_null() {
                            None
                        } else {
                            Some(next_attachment_renderer_object)
                        }
                    },
                );

            if slot_index == 0 {
                blend_mode = next_blend_mode;
                attachment_renderer_object = next_attachment_renderer_object;
            }
            if blend_mode != next_blend_mode
                || attachment_renderer_object != next_attachment_renderer_object
            {
                let mut finished = std::mem::replace(&mut current, take_renderable(spare));
                finished.blend_mode = blend_mode;
                finished.attachment_renderer_object = attachment_renderer_object;
                renderables.push(finished);
                vertex_base = 0;
                index_base = 0;
            }
            blend_mode = next_blend_mode;
            attachment_renderer_object = next_attachment_renderer_object;

            let (color, dark_color) = if let Some(mesh_attachment) =
                slot.attachment().and_then(|a| a.as_mesh())
            {
                let mut color = mesh_attachment.color() * slot.color() * skeleton.color();
                let mut dark_color = slot.dark_color().unwrap_or_default();
                if self.premultiplied_alpha {
                    color.premultiply_alpha();
                    dark_color *= color.a;
                    dark_color.a = 1.0;
                } else {
                    dark_color.a = 0.;
                }
                color = match self.color_space {
                    ColorSpace::SRGB => color,
                    ColorSpace::Linear => color.nonlinear_to_linear(),
                };

                dark_color = match self.color_space {
                    ColorSpace::SRGB => dark_color,
                    ColorSpace::Linear => dark_color.nonlinear_to_linear(),
                };

                // `world_vertices_length` counts floats (two per vertex).
                let vertex_count =
                    usize::try_from(mesh_attachment.world_vertices_length()).unwrap_or(0) / 2;
                current
                    .uvs
                    .resize(vertex_base as usize + vertex_count, [0., 0.]);
                for i in 0..vertex_count {
                    current
                        .vertices
                        .push([world_vertices[i * 2], world_vertices[i * 2 + 1]]);

                    current.colors.push([color.r, color.g, color.b, color.a]);
                    current.dark_colors.push([
                        dark_color.r,
                        dark_color.g,
                        dark_color.b,
                        dark_color.a,
                    ]);
                }

                // UVs need to be copied from the indices. I'm not entirely sure why, but it can lead to crashes otherwise.
                macro_rules! copy_uvs {
                    ($i:ident) => {
                        let index = *mesh_attachment.triangles().offset($i);
                        current.uvs[vertex_base as usize + index as usize] = [
                            *mesh_attachment.c_ptr_mut().uvs.offset(index as isize * 2),
                            *mesh_attachment
                                .c_ptr_mut()
                                .uvs
                                .offset(index as isize * 2 + 1),
                        ];
                        let index = *mesh_attachment.triangles().offset($i + 1);
                        current.uvs[vertex_base as usize + index as usize] = [
                            *mesh_attachment.c_ptr_mut().uvs.offset(index as isize * 2),
                            *mesh_attachment
                                .c_ptr_mut()
                                .uvs
                                .offset(index as isize * 2 + 1),
                        ];
                        let index = *mesh_attachment.triangles().offset($i + 2);
                        current.uvs[vertex_base as usize + index as usize] = [
                            *mesh_attachment.c_ptr_mut().uvs.offset(index as isize * 2),
                            *mesh_attachment
                                .c_ptr_mut()
                                .uvs
                                .offset(index as isize * 2 + 1),
                        ];
                    };
                }

                if matches!(self.cull_direction, CullDirection::CounterClockwise) {
                    for i in (0..mesh_attachment.triangles_count() as isize).step_by(3) {
                        unsafe {
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i + 2));
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i + 1));
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i));
                            copy_uvs!(i);
                        }
                    }
                } else {
                    for i in (0..mesh_attachment.triangles_count() as isize).step_by(3) {
                        unsafe {
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i));
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i + 1));
                            current
                                .indices
                                .push(vertex_base + *mesh_attachment.triangles().offset(i + 2));
                            copy_uvs!(i);
                        }
                    }
                }

                (color, dark_color)
            } else if let Some(region_attachment) = slot.attachment().and_then(|a| a.as_region()) {
                let mut color = region_attachment.color() * slot.color() * skeleton.color();
                let mut dark_color = slot.dark_color().unwrap_or_default();
                if self.premultiplied_alpha {
                    color.premultiply_alpha();
                    dark_color *= color.a;
                    dark_color.a = 1.0;
                } else {
                    dark_color.a = 0.;
                }
                color = match self.color_space {
                    ColorSpace::SRGB => color,
                    ColorSpace::Linear => color.nonlinear_to_linear(),
                };

                dark_color = match self.color_space {
                    ColorSpace::SRGB => dark_color,
                    ColorSpace::Linear => dark_color.nonlinear_to_linear(),
                };

                for i in 0..4 {
                    current
                        .vertices
                        .push([world_vertices[i * 2], world_vertices[i * 2 + 1]]);

                    current.uvs.push([
                        region_attachment.uvs()[i * 2],
                        region_attachment.uvs()[i * 2 + 1],
                    ]);

                    current.colors.push([color.r, color.g, color.b, color.a]);
                    current.dark_colors.push([
                        dark_color.r,
                        dark_color.g,
                        dark_color.b,
                        dark_color.a,
                    ]);
                }

                if matches!(self.cull_direction, CullDirection::CounterClockwise) {
                    current.indices.push(vertex_base + 2);
                    current.indices.push(vertex_base + 1);
                    current.indices.push(vertex_base);
                    current.indices.push(vertex_base);
                    current.indices.push(vertex_base + 3);
                    current.indices.push(vertex_base + 2);
                } else {
                    current.indices.push(vertex_base);
                    current.indices.push(vertex_base + 1);
                    current.indices.push(vertex_base + 2);
                    current.indices.push(vertex_base + 2);
                    current.indices.push(vertex_base + 3);
                    current.indices.push(vertex_base);
                }

                (color, dark_color)
            } else {
                unreachable!();
            };

            if let Some(clipper) = clipper.as_deref_mut() {
                if clipper.is_clipping() {
                    for i in index_base..current.indices.len() as u16 {
                        current.indices[i as usize] -= vertex_base;
                    }
                    unsafe {
                        clipper.clip_triangles(
                            &mut current.vertices.as_mut_slice()[(vertex_base as usize)..],
                            &mut current.indices.as_mut_slice()[(index_base as usize)..],
                            &mut current.uvs.as_mut_slice()[(vertex_base as usize)..],
                            2,
                        );
                        let clipped_triangles_size =
                            (*clipper.c_ptr_ref().clippedTriangles).size as usize;
                        let clipped_vertices_size =
                            (*clipper.c_ptr_ref().clippedVertices).size as usize;
                        let clipped_uvs_size = (*clipper.c_ptr_ref().clippedUVs).size as usize;
                        current.colors.resize(
                            vertex_base as usize + (clipped_vertices_size / 2),
                            [color.r, color.g, color.b, color.a],
                        );
                        current.dark_colors.resize(
                            vertex_base as usize + (clipped_vertices_size / 2),
                            [dark_color.r, dark_color.g, dark_color.b, dark_color.a],
                        );
                        current
                            .indices
                            .resize(index_base as usize + clipped_triangles_size, 0);
                        std::ptr::copy_nonoverlapping(
                            (*clipper.c_ptr_ref().clippedTriangles).items,
                            current.indices.as_mut_ptr().offset(index_base as isize),
                            clipped_triangles_size,
                        );
                        current
                            .vertices
                            .resize(vertex_base as usize + clipped_vertices_size / 2, [0., 0.]);
                        std::ptr::copy_nonoverlapping(
                            (*clipper.c_ptr_ref().clippedVertices).items,
                            current
                                .vertices
                                .as_mut_ptr()
                                .offset(vertex_base as isize)
                                .cast::<f32>(),
                            clipped_vertices_size,
                        );
                        current
                            .uvs
                            .resize(vertex_base as usize + clipped_uvs_size / 2, [0., 0.]);
                        std::ptr::copy_nonoverlapping(
                            (*clipper.c_ptr_ref().clippedUVs).items,
                            current
                                .uvs
                                .as_mut_ptr()
                                .offset(vertex_base as isize)
                                .cast::<f32>(),
                            clipped_uvs_size,
                        );
                    }
                    for i in index_base..current.indices.len() as u16 {
                        current.indices[i as usize] += vertex_base;
                    }
                }
            }

            vertex_base = current.vertices.len() as u16;
            index_base = current.indices.len() as u16;

            if let Some(clipper) = clipper.as_deref_mut() {
                clipper.clip_end(&slot);
            }
        }

        if !current.indices.is_empty() {
            current.blend_mode = blend_mode;
            current.attachment_renderer_object = attachment_renderer_object;
            renderables.push(current);
        } else {
            current.clear();
            spare.push(current);
        }

        if let Some(clipper) = clipper {
            clipper.clip_end2();
        }
        renderables
    }
}

#[cfg(test)]
mod test {
    use crate::test::TestAsset;

    use super::*;

    fn drawer() -> CombinedDrawer {
        CombinedDrawer {
            cull_direction: CullDirection::Clockwise,
            premultiplied_alpha: false,
            color_space: ColorSpace::Linear,
        }
    }

    /// Ensure all the example assets draw without error.
    #[test]
    fn combined_drawer() {
        for json in [true, false] {
            for example_asset in TestAsset::all() {
                let (mut skeleton, _) = example_asset.instance(json);
                let drawer = drawer();
                let mut clipper = SkeletonClipping::new();
                let renderables = drawer.draw(&mut skeleton, Some(&mut clipper));
                assert!(!renderables.is_empty());
            }
        }
    }

    /// `draw_into` matches `draw` output.
    #[test]
    fn combined_drawer_into_matches_draw() {
        for json in [true, false] {
            for example_asset in TestAsset::all() {
                let (mut skeleton, _) = example_asset.instance(json);
                let mut clipper = SkeletonClipping::new();
                let expected = drawer().draw(&mut skeleton, Some(&mut clipper));
                let (mut skeleton, _) = example_asset.instance(json);
                let mut clipper = SkeletonClipping::new();
                let mut buffer = CombinedDrawBuffer::new();
                let actual = drawer().draw_into(&mut skeleton, Some(&mut clipper), &mut buffer);
                assert_eq!(actual.len(), expected.len());
                for (actual, expected) in actual.iter().zip(&expected) {
                    assert_eq!(actual.vertices, expected.vertices);
                    assert_eq!(actual.uvs, expected.uvs);
                    assert_eq!(actual.colors, expected.colors);
                    assert_eq!(actual.dark_colors, expected.dark_colors);
                    assert_eq!(actual.indices, expected.indices);
                    assert_eq!(actual.blend_mode, expected.blend_mode);
                    assert_eq!(
                        actual.attachment_renderer_object,
                        expected.attachment_renderer_object
                    );
                }
            }
        }
    }

    /// Repeated `draw_into` calls reuse the buffer's allocations.
    #[test]
    fn combined_drawer_into_reuses_buffers() {
        for example_asset in TestAsset::all() {
            let (mut skeleton, _) = example_asset.instance(true);
            let drawer = drawer();
            let mut clipper = SkeletonClipping::new();
            let mut buffer = CombinedDrawBuffer::new();
            let first = drawer.draw_into(&mut skeleton, Some(&mut clipper), &mut buffer);
            let first_buffers: Vec<_> = first
                .iter()
                .map(|r| {
                    (
                        r.vertices.as_ptr() as usize,
                        r.vertices.capacity(),
                        r.uvs.as_ptr() as usize,
                        r.colors.as_ptr() as usize,
                        r.dark_colors.as_ptr() as usize,
                        r.indices.as_ptr() as usize,
                        r.indices.capacity(),
                    )
                })
                .collect();
            let second = drawer.draw_into(&mut skeleton, Some(&mut clipper), &mut buffer);
            let mut second_buffers: Vec<_> = second
                .iter()
                .map(|r| {
                    (
                        r.vertices.as_ptr() as usize,
                        r.vertices.capacity(),
                        r.uvs.as_ptr() as usize,
                        r.colors.as_ptr() as usize,
                        r.dark_colors.as_ptr() as usize,
                        r.indices.as_ptr() as usize,
                        r.indices.capacity(),
                    )
                })
                .collect();
            assert_eq!(second.len(), first_buffers.len());
            let mut first_sorted = first_buffers;
            first_sorted.sort_unstable();
            second_buffers.sort_unstable();
            assert_eq!(second_buffers, first_sorted, "buffers reused across draws");
        }
    }
}
