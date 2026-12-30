//! The picture on the screen: a flat view into the stitched panorama. A shader makes it.

use std::sync::Mutex;

use eframe::egui::{PaintCallbackInfo, Vec2};
use eframe::egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu;

use crate::media::{Live, Picture};

/// Where the user looks: angles in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// To the right.
    pub yaw: f32,
    /// Up.
    pub pitch: f32,
    /// The field of view along the longer side of the window.
    pub fov: f32,
}

impl Default for View {
    fn default() -> Self {
        View {
            yaw: 0.0,
            pitch: 0.0,
            fov: 90f32.to_radians(),
        }
    }
}

impl View {
    /// Turns the view with the mouse: the point under it stays under it (exact at the centre). `by` and `size` are in
    /// points of the window.
    pub fn drag(&mut self, by: Vec2, size: Vec2) {
        let angle = 2.0 * (self.fov / 2.0).tan() / size.max_elem().max(1.0);
        self.yaw = (self.yaw - by.x * angle).rem_euclid(std::f32::consts::TAU);
        let limit = std::f32::consts::FRAC_PI_2;
        self.pitch = (self.pitch + by.y * angle).clamp(-limit, limit);
    }

    /// Makes the field of view smaller for a `factor` above 1.
    pub fn zoom(&mut self, factor: f32) {
        self.fov = (self.fov / factor).clamp(30f32.to_radians(), 120f32.to_radians());
    }

    /// The tangent of half the field of view, in x and y.
    fn tan(&self, size: Vec2) -> [f32; 2] {
        let tan = (self.fov / 2.0).tan();
        [size.x, size.y].map(|side| tan * side / size.max_elem().max(1.0))
    }

    /// The number of cells of the mesh for the lens pictures: none is wider than 2 degrees. With 1 degree, a wide view
    /// takes 8 to 22 ms for each frame, and the picture is the same (the largest error is 0.3 pixel of a lens picture).
    fn cells(&self, size: Vec2) -> [usize; 2] {
        self.tan(size)
            .map(|tan| (2.0 * tan / 2f32.to_radians()).ceil().max(1.0) as usize)
    }

    /// The corners of the mesh, row by row: the place in the window (-1 to 1), then the values of [`Live::points`].
    fn mesh(&self, size: Vec2, live: &Live) -> insta360_stitch::Result<Vec<[f32; 7]>> {
        let [columns, rows] = self.cells(size);
        let directions = insta360_stitch::view_directions(
            self.yaw.to_degrees().into(),
            self.pitch.to_degrees().into(),
            self.fov.to_degrees().into(),
            f64::from(size.x.max(1.0)) / f64::from(size.y.max(1.0)),
            columns + 1,
            rows + 1,
        )?;
        let points = live.points(&directions)?;
        let corners = (0..=rows).flat_map(|row| (0..=columns).map(move |column| (column, row)));
        Ok(corners
            .zip(points.as_chunks::<5>().0)
            .map(|((column, row), &[x0, y0, x1, y1, weight])| {
                let x = 2.0 * column as f32 / columns as f32 - 1.0;
                let y = 1.0 - 2.0 * row as f32 / rows as f32;
                [x, y, x0, y0, x1, y1, weight]
            })
            .collect())
    }
}

/// The shader and the picture, in the memory of the GPU.
pub struct Screen {
    pipeline: wgpu::RenderPipeline,
    /// Draws the lens pictures.
    lenses: wgpu::RenderPipeline,
    view: wgpu::Buffer,
    sampler: wgpu::Sampler,
    planes: Option<Planes>,
    /// The mesh of the lens pictures of `planes`, and the number of its cells.
    mesh: Option<(wgpu::Buffer, wgpu::Buffer, [usize; 2])>,
    live: Option<Live>,
}

/// The size of the picture, if it is YUV, and if it has the lens pictures.
type Shape = (usize, usize, bool, bool);

struct Planes {
    shape: Shape,
    textures: Vec<wgpu::Texture>,
    group: wgpu::BindGroup,
}

impl Screen {
    /// `format`: the format of the window. shortcut: egui selects a format that is not sRGB when there is one, and all
    /// the systems we know have one. If a system has none, the picture is too light: convert the colours in the shader.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("view.wgsl"));
        let pipeline = |label, corner, pixel, buffers: &[Option<wgpu::VertexBufferLayout>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(corner),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(pixel),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let mesh = wgpu::VertexBufferLayout {
            array_stride: 28,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4, 2 => Float32],
        };
        Screen {
            pipeline: pipeline("view", "corner", "pixel", &[]),
            lenses: pipeline("lenses", "lens_corner", "lens_pixel", &[Some(mesh)]),
            view: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("view"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                // The left and the right edge of a panorama are the same place.
                address_mode_u: wgpu::AddressMode::Repeat,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            planes: None,
            mesh: None,
            live: None,
        }
    }

    /// Copies a new picture to the GPU.
    pub fn set_picture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, picture: &Picture) {
        let &Picture {
            width, height, yuv, ..
        } = picture;
        // Width, height and bytes for each pixel of the planes.
        let shapes = match yuv {
            true => [
                (width, height, 1),
                (width / 2, height / 2, 1),
                (width / 2, height / 2, 1),
            ],
            false => [(width, height, 4), (1, 1, 1), (1, 1, 1)],
        };
        let extent = |width: usize, height: usize| wgpu::Extent3d {
            width: width as u32,
            height: height as u32,
            depth_or_array_layers: 1,
        };
        self.live = picture.live.clone();
        let shape = (width, height, yuv, self.live.is_some());
        if self.planes.as_ref().map(|planes| planes.shape) != Some(shape) {
            // The old textures go first: a large photo needs hundreds of MB.
            self.planes = None;
            let textures: Vec<wgpu::Texture> = shapes
                .iter()
                .map(|&(width, height, bytes)| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("picture"),
                        size: extent(width, height),
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: match bytes {
                            4 => wgpu::TextureFormat::Rgba8Unorm,
                            _ => wgpu::TextureFormat::R8Unorm,
                        },
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                })
                .collect();
            let views: Vec<_> = textures
                .iter()
                .map(|t| t.create_view(&Default::default()))
                .collect();
            let mut entries = vec![wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&self.sampler),
            }];
            // The mesh has the view.
            let pipeline = match self.live {
                Some(_) => &self.lenses,
                None => {
                    let resource = self.view.as_entire_binding();
                    entries.push(wgpu::BindGroupEntry {
                        binding: 0,
                        resource,
                    });
                    &self.pipeline
                }
            };
            entries.extend(views.iter().zip(2..).map(|(view, binding)| {
                let resource = wgpu::BindingResource::TextureView(view);
                wgpu::BindGroupEntry { binding, resource }
            }));
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("picture"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            });
            self.planes = Some(Planes {
                shape,
                textures,
                group,
            });
        }
        let textures = self.planes.iter().flat_map(|planes| &planes.textures);
        let mut data = &picture.data[..];
        for (texture, (width, height, bytes)) in textures.zip(shapes) {
            if data.is_empty() {
                break;
            }
            let (plane, rest) = data.split_at(width * height * bytes);
            data = rest;
            // In parts: one copy of a large photo is larger than the largest buffer of some GPUs.
            for (i, rows) in plane.chunks(width * bytes * 512).enumerate() {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 512 * i as u32,
                            z: 0,
                        },
                        ..texture.as_image_copy()
                    },
                    rows,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some((width * bytes) as u32),
                        rows_per_image: None,
                    },
                    extent(width, rows.len() / (width * bytes)),
                );
            }
        }
    }

    /// `size`: the size of the window part with the view.
    pub fn set_view(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, view: View, size: Vec2) {
        if let Some(live) = &self.live {
            // An error is not possible: the frame and the angles are in their limits.
            let mesh = view.mesh(size, live).unwrap_or_default();
            let cells = view.cells(size);
            if self.mesh.as_ref().is_none_or(|mesh| mesh.2 != cells) {
                self.mesh = Some(mesh_buffers(device, queue, cells));
            }
            let corners: Vec<u8> = (mesh.as_flattened().iter())
                .flat_map(|value| value.to_le_bytes())
                .collect();
            if let Some((buffer, ..)) = &self.mesh {
                queue.write_buffer(buffer, 0, &corners);
            }
            return;
        }
        let yuv = self.planes.as_ref().is_some_and(|planes| planes.shape.2);
        let tan = view.tan(size);
        let mut bytes = Vec::with_capacity(32);
        for value in [view.yaw, view.pitch, tan[0], tan[1]] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(u32::from(yuv).to_le_bytes());
        bytes.resize(32, 0);
        queue.write_buffer(&self.view, 0, &bytes);
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        let Some(planes) = &self.planes else {
            return;
        };
        match (&self.live, &self.mesh) {
            (Some(_), Some((corners, cells, [columns, rows]))) => {
                pass.set_pipeline(&self.lenses);
                pass.set_bind_group(0, &planes.group, &[]);
                pass.set_vertex_buffer(0, corners.slice(..));
                pass.set_index_buffer(cells.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..6 * (columns * rows) as u32, 0, 0..1);
            }
            (Some(_), None) => {}
            (None, _) => {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &planes.group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
    }
}

/// The buffers for a mesh of `columns` x `rows` cells: its corners, and the two triangles of each cell.
fn mesh_buffers(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    [columns, rows]: [usize; 2],
) -> (wgpu::Buffer, wgpu::Buffer, [usize; 2]) {
    let buffer = |size, usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mesh"),
            size: size as u64,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    let corners = buffer(28 * (columns + 1) * (rows + 1), wgpu::BufferUsages::VERTEX);
    let cells = buffer(24 * columns * rows, wgpu::BufferUsages::INDEX);
    let line = columns as u32 + 1;
    let triangles: Vec<u8> = (0..rows as u32)
        .flat_map(|row| (0..columns as u32).map(move |column| row * line + column))
        .flat_map(|at| [at, at + 1, at + line, at + 1, at + line, at + line + 1])
        .flat_map(u32::to_le_bytes)
        .collect();
    queue.write_buffer(&cells, 0, &triangles);
    (corners, cells, [columns, rows])
}

/// One frame of the window. egui calls it while it paints.
pub struct Paint {
    pub view: View,
    pub size: Vec2,
    /// The new picture, if there is one.
    pub picture: Mutex<Option<Picture>>,
}

impl CallbackTrait for Paint {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(screen) = resources.get_mut::<Screen>() {
            if let Some(picture) = self.picture.lock().unwrap().take() {
                screen.set_picture(device, queue, &picture);
            }
            screen.set_view(device, queue, self.view, self.size);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        if let Some(screen) = resources.get::<Screen>() {
            screen.draw(pass);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use insta360_stitch::{LiveView, Stitcher};

    use super::*;
    use crate::trailer::skipped;

    /// A GPU without a window. It can be a software GPU.
    fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
        let mut instance = wgpu::InstanceDescriptor::new_without_display_handle();
        instance.backends = wgpu::Backends::PRIMARY;
        let instance = wgpu::Instance::new(instance);
        let adapter = wgpu::RequestAdapterOptions::default();
        let adapter = pollster::block_on(instance.request_adapter(&adapter)).ok()?;
        pollster::block_on(adapter.request_device(&Default::default())).ok()
    }

    /// The view as RGBA, from the shader.
    fn drawn(
        (device, queue): &(wgpu::Device, wgpu::Queue),
        picture: &Picture,
        view: View,
        (width, height): (u32, u32),
    ) -> Vec<u8> {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut screen = Screen::new(device, format);
        screen.set_picture(device, queue, picture);
        screen.set_view(device, queue, view, Vec2::new(width as f32, height as f32));
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(width * height * 4),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        let target_view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        });
        screen.draw(&mut pass);
        drop(pass);
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &out,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * 4),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        queue.submit([encoder.finish()]);
        out.map_async(wgpu::MapMode::Read, .., |mapped| mapped.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        out.get_mapped_range(..).unwrap().to_vec()
    }

    #[test]
    fn the_shader_shows_the_part_of_the_panorama_at_the_view() {
        let Some(gpu) = gpu() else {
            return skipped("INSTA360_EXPECT_GPU", "no GPU");
        };
        // Red goes from the left edge to the right edge and back, green from the top to the bottom.
        let (width, height) = (1024, 512);
        let red = |u: f32| 255.0 * (1.0 - (2.0 * u.rem_euclid(1.0) - 1.0).abs());
        let picture = Picture {
            width,
            height,
            yuv: false,
            live: None,
            data: (0..width * height)
                .flat_map(|i| {
                    let (x, y) = ((i % width) as f32, (i / width) as f32);
                    let green = 255.0 * (y + 0.5) / height as f32;
                    [red((x + 0.5) / width as f32) as u8, green as u8, 0, 255]
                })
                .collect(),
        };
        for (yaw, pitch, fov, size) in [
            (0f32, 0f32, 90f32, (256u32, 128u32)),
            (100.0, 35.0, 60.0, (256, 200)),
            // Over the edge of the panorama, and a high window.
            (175.0, -50.0, 120.0, (64, 256)),
            (250.0, 90.0, 30.0, (128, 128)),
        ] {
            let view = View {
                yaw: yaw.to_radians(),
                pitch: pitch.to_radians(),
                fov: fov.to_radians(),
            };
            let shown = drawn(&gpu, &picture, view, size);
            let side = size.0.max(size.1) as f32;
            for (i, pixel) in shown.chunks(4).enumerate() {
                let (x, y) = ((i as u32 % size.0) as f32, (i as u32 / size.0) as f32);
                // The ray of the pixel, turned up by the pitch and then to the right by the yaw.
                let scale = 2.0 * (view.fov / 2.0).tan() / side;
                let ray = [
                    (x + 0.5 - size.0 as f32 / 2.0) * scale,
                    (size.1 as f32 / 2.0 - y - 0.5) * scale,
                    1.0,
                ];
                let up = ray[1] * view.pitch.cos() + ray[2] * view.pitch.sin();
                let front = ray[2] * view.pitch.cos() - ray[1] * view.pitch.sin();
                let longitude = ray[0].atan2(front) + view.yaw;
                let latitude = up.atan2(ray[0].hypot(front));
                let want = [
                    red(0.5 + longitude / std::f32::consts::TAU),
                    255.0 * (0.5 - latitude / std::f32::consts::PI),
                ];
                for (&is, want) in pixel.iter().zip(want) {
                    let far = (f32::from(is) - want).abs();
                    assert!(far < 2.5, "{view:?} at {x} {y}: {pixel:?}, not {want}");
                }
            }
        }
    }

    #[test]
    fn the_lens_pictures_show_the_same_as_the_stitched_picture() {
        let Some(gpu) = gpu() else {
            return skipped("INSTA360_EXPECT_GPU", "no GPU");
        };
        let photo = include_bytes!("../../../tests/fixtures/synthetic_x5.insp");
        let stitcher = Stitcher::new(insta360_stitch::parse_trailer(photo).unwrap());
        let size = 960;
        // Each lens has its own soft pattern.
        let level = |lens: usize, x: usize, y: usize| {
            let (x, y) = (x as f32 / size as f32, y as f32 / size as f32);
            let wave = (9.0 * x + 2.0 * lens as f32).sin() * (7.0 * y).cos();
            (128.0 + 60.0 * wave) as u8
        };
        let pixels = |lens, y| (0..size).map(move |x| level(lens, x, y));
        let rows = (0..size).flat_map(|y| pixels(0, y).chain(pixels(1, y)));
        let source = insta360_stitch::Image {
            width: 2 * size,
            height: size,
            channels: 3,
            data: &rows.flat_map(|level| [level; 3]).collect::<Vec<u8>>(),
        };
        let stitched = insta360_stitch::stitch_photo(&source, &stitcher.model(size).unwrap());
        let stitched = Picture {
            width: 2 * size,
            height: size,
            yuv: false,
            live: None,
            data: (stitched.unwrap().chunks(3))
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        let luma = (0..2).flat_map(|lens| (0..size).flat_map(move |y| pixels(lens, y)));
        let lenses = Picture {
            width: size,
            height: 2 * size,
            yuv: true,
            live: Some(Live {
                view: Arc::new(LiveView::photo(&stitcher, size).unwrap()),
                n: 0,
                band: 1.0,
            }),
            data: luma.chain(vec![128; size * size]).collect(),
        };
        // At 90 and 270 degrees, the seam goes through the view: there, the stitch changes the picture.
        for (yaw, pitch, fov, window, most) in [
            (0f32, 0f32, 70f32, (256, 128), 3),
            (20.0, 30.0, 60.0, (128, 256), 3),
            (180.0, -25.0, 75.0, (192, 200), 3),
            (90.0, 10.0, 100.0, (256, 128), 255),
            (270.0, -80.0, 120.0, (256, 200), 255),
        ] {
            let view = View {
                yaw: yaw.to_radians(),
                pitch: pitch.to_radians(),
                fov: fov.to_radians(),
            };
            let shown = drawn(&gpu, &lenses, view, window);
            let want = drawn(&gpu, &stitched, view, window);
            let mut far: Vec<u8> = (shown.iter().zip(&want))
                .map(|(a, b)| a.abs_diff(*b))
                .collect();
            far.sort_unstable();
            let (middle, last) = (far[far.len() * 6 / 10], far[far.len() - 1]);
            assert!(middle <= 2 && last <= most, "{view:?}: {middle}, {last}");
        }
    }

    #[test]
    fn a_high_picture_is_complete() {
        let Some(gpu) = gpu() else {
            return skipped("INSTA360_EXPECT_GPU", "no GPU");
        };
        // The upper half is black, the lower half is white. The picture goes to the GPU in more than one block.
        let (width, height) = (64, 1200);
        let level = |i: usize| if i < width * height / 2 { 0 } else { 255 };
        let picture = Picture {
            width,
            height,
            yuv: false,
            live: None,
            data: (0..width * height).flat_map(|i| [level(i); 4]).collect(),
        };
        for (pitch, level) in [(60f32, 0), (-60.0, 255)] {
            let view = View {
                pitch: pitch.to_radians(),
                ..View::default()
            };
            let shown = drawn(&gpu, &picture, view, (64, 64));
            assert!(shown.chunks(4).all(|p| p[..3] == [level; 3]), "{pitch}");
        }
    }

    #[test]
    fn the_shader_changes_yuv_to_the_colours_of_bt_709() {
        let Some(gpu) = gpu() else {
            return skipped("INSTA360_EXPECT_GPU", "no GPU");
        };
        // Pure red, green and blue, white and black in full range.
        for (yuv, rgb) in [
            ([54, 99, 255], [254, 0, 0]),
            ([182, 30, 12], [0, 255, 0]),
            ([18, 255, 116], [0, 0, 255]),
            ([255, 128, 128], [255, 255, 255]),
            ([0, 128, 128], [0, 0, 0]),
        ] {
            let picture = Picture {
                width: 8,
                height: 4,
                yuv: true,
                live: None,
                data: [vec![yuv[0]; 32], vec![yuv[1]; 8], vec![yuv[2]; 8]].concat(),
            };
            let shown = drawn(&gpu, &picture, View::default(), (64, 64));
            for (is, want) in shown.iter().zip(rgb) {
                assert!(is.abs_diff(want) <= 2, "{yuv:?}: {:?}", &shown[..3]);
            }
        }
    }

    #[test]
    fn the_mouse_turns_and_zooms_the_view_up_to_its_limits() {
        let size = Vec2::new(800.0, 400.0);
        let mut view = View::default();
        view.drag(Vec2::new(8.0, 0.0), size);
        assert!((view.yaw.to_degrees() - (360.0 - 1.146)).abs() < 0.01);
        view.drag(Vec2::new(0.0, 100_000.0), size);
        assert_eq!(view.pitch, std::f32::consts::FRAC_PI_2);
        view.zoom(1000.0);
        assert!((view.fov.to_degrees() - 30.0).abs() < 1e-3);
        view.zoom(0.001);
        assert!((view.fov.to_degrees() - 120.0).abs() < 1e-3);
    }
}
