//! Draws the picture halfway between two, entirely on the graphics card.
//!
//! Both pictures are reduced several times. The movement of each block is
//! searched first on the smallest copies and then refined on the larger ones,
//! and the new picture takes its pixels from both along that movement.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;

use glow::HasContext;
use khronos_egl as egl;

use super::gbm;
use crate::types::{DmabufFrame, DmabufPlane, FramePixels, Owner, VideoFrame};

const EGL_PLATFORM_GBM: egl::Enum = 0x31D7;
const EGL_LINUX_DMA_BUF: egl::Enum = 0x3270;
const EGL_DRM_FOURCC: usize = 0x3271;
const EGL_PLANE_FD: usize = 0x3272;
const EGL_PLANE_OFFSET: usize = 0x3273;
const EGL_PLANE_PITCH: usize = 0x3274;
const EGL_PLANE_MODIFIER_LOW: usize = 0x3443;
const EGL_PLANE_MODIFIER_HIGH: usize = 0x3444;

/// Each copy is half the size of the previous one, from a quarter down.
const LEVELS: usize = 4;
/// Pictures being shown, waiting to be shown and being drawn.
const OUTPUTS: usize = 8;
/// Changes are measured in areas, and read back by the processor.
const CHANGE_SIZE: (i32, i32) = (32, 18);

type AttachImage = unsafe extern "system" fn(u32, *const c_void);

struct Pass {
    program: glow::Program,
}

#[derive(Clone, Copy)]
struct Surface {
    texture: glow::Texture,
    target: glow::Framebuffer,
    size: (i32, i32),
}

/// One picture and its reduced copies.
struct Picture {
    luma: Option<Plane>,
    chroma: Option<Plane>,
    levels: Vec<Surface>,
    /// The same, with how much each spot shines over what surrounds it.
    lamps: Vec<Surface>,
    /// Whether `lamps` belongs to this picture already.
    lit: bool,
    /// Keeps the decoder from writing over the picture.
    frame: Option<VideoFrame>,
}

struct Plane {
    texture: glow::Texture,
    image: Option<egl::Image>,
}

struct Output {
    memory: Arc<gbm::Memory>,
    luma: Surface,
    chroma: Surface,
    images: [egl::Image; 2],
    chroma_offset: u32,
}

/// How much two pictures differ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    /// Average difference, in steps of brightness out of 255.
    pub average: f32,
    /// Share of the picture with a visible difference.
    pub area: f32,
}

pub struct Engine {
    outputs: Vec<Output>,
    layout: Option<u64>,
    size: (u32, u32),
    pictures: [Picture; 2],
    fields: Vec<Surface>,
    /// Where the blocks of the second picture were halfway.
    landed: Option<Surface>,
    depth: Option<glow::Renderbuffer>,
    settled: Surface2,
    /// Where the game writes over the picture, now and before.
    fixed: Surface2,
    /// The same, taking in what surrounds the text.
    written: Option<Surface>,
    change: Option<Surface>,
    copy: Pass,
    quarter: Pass,
    changes: Pass,
    leftovers: Pass,
    coarse: Pass,
    refine: Pass,
    touch: Pass,
    gaps: Pass,
    land: Pass,
    median: Pass,
    lamp: Pass,
    lamps: Pass,
    still: Pass,
    around: Pass,
    luma: Pass,
    chroma: Pass,
    attach: AttachImage,
    hurried: bool,
    gl: glow::Context,
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    context: egl::Context,
    // Last, so that everything above is gone before the device closes.
    device: gbm::Device,
}

/// What is known of this pair and of the previous one.
#[derive(Default)]
struct Surface2([Option<Surface>; 2]);

const COMMON: &str = include_str!("shaders/common.glsl");
const SCREEN: &str = include_str!("shaders/screen.vert");

impl Engine {
    pub fn new() -> Result<Self, String> {
        let device = gbm::Device::open()?;
        let egl = egl::Instance::new(egl::Static);
        // SAFETY: the pointer comes from an open gbm device that outlives it.
        let display = unsafe {
            egl.get_platform_display(EGL_PLATFORM_GBM, device.raw(), &[egl::ATTRIB_NONE])
        }
        .map_err(|err| format!("no display: {err}"))?;
        egl.initialize(display)
            .map_err(|err| format!("no EGL: {err}"))?;
        egl.bind_api(egl::OPENGL_ES_API)
            .map_err(|err| err.to_string())?;
        let config = egl
            .choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    0,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_ES3_BIT,
                    egl::NONE,
                ],
            )
            .map_err(|err| err.to_string())?
            .ok_or("no graphics configuration")?;
        let attributes = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            1,
            egl::NONE,
        ];
        let context = egl
            .create_context(display, config, None, &attributes)
            .map_err(|err| format!("no OpenGL ES 3.1: {err}"))?;
        egl.make_current(display, None, None, Some(context))
            .map_err(|err| err.to_string())?;
        let hurried = gbm::hurry_new_context();
        let load = |name: &str| {
            egl.get_proc_address(name)
                .map_or(std::ptr::null(), |found| found as *const c_void)
        };
        // SAFETY: the context is current on this thread, the only one using it.
        let gl = unsafe { glow::Context::from_loader_function(load) };
        let attach = load("glEGLImageTargetTexture2DOES");
        if attach.is_null() {
            return Err("the graphics card cannot share pictures".to_string());
        }
        // SAFETY: this is the signature the extension defines for that name.
        let attach = unsafe { std::mem::transmute::<*const c_void, AttachImage>(attach) };
        let search = include_str!("shaders/search.frag");
        let between = include_str!("shaders/between.frag");
        let pass = |defines: &str, body: &str| Pass::new(&gl, defines, body);
        let copy = pass("", include_str!("shaders/copy.frag"))?;
        let quarter = pass("", include_str!("shaders/quarter.frag"))?;
        let changes = pass("", include_str!("shaders/change.frag"))?;
        let leftovers = pass("", include_str!("shaders/leftover.frag"))?;
        let coarse = pass(
            "#define COARSE\n#define ARRIVED\n#define REACH_X 11\n#define REACH_Y 5\n#define SPREAD 1.25\n#define ROUNDS 1\n#define ENOUGH 0.0\n",
            search,
        )?;
        let refine = pass(
            "#define ARRIVED\n#define SPREAD 1.5\n#define ROUNDS 1\n#define ENOUGH 0.7\n",
            search,
        )?;
        let touch = pass(
            "#define SPREAD 1.5\n#define ROUNDS 1\n#define ENOUGH 0.7\n",
            search,
        )?;
        let gaps = pass("", include_str!("shaders/gaps.frag"))?;
        let land = Pass::with_vertices(
            &gl,
            "#define CLEAR 1.0\n#define AROUND 0.1\n#define WIDE 2.0\n",
            include_str!("shaders/land.vert"),
            include_str!("shaders/land.frag"),
        )?;
        let median = pass("", include_str!("shaders/median.frag"))?;
        let lamps = include_str!("shaders/lamps.frag");
        let lamp = pass("#define FIRST\n", lamps)?;
        let lamps = pass("", lamps)?;
        let still = pass("", include_str!("shaders/fixed.frag"))?;
        let around = pass("", include_str!("shaders/around.frag"))?;
        let luma = pass("", between)?;
        let chroma = pass("#define CHROMA\n", between)?;
        // SAFETY: plain state of the current context.
        unsafe {
            let array = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(array));
            gl.disable(glow::BLEND);
            gl.disable(glow::DITHER);
        }
        Ok(Self {
            outputs: Vec::new(),
            layout: None,
            size: (0, 0),
            pictures: [Picture::empty(), Picture::empty()],
            fields: Vec::new(),
            landed: None,
            depth: None,
            settled: Surface2::default(),
            fixed: Surface2::default(),
            written: None,
            change: None,
            copy,
            quarter,
            changes,
            leftovers,
            coarse,
            refine,
            touch,
            gaps,
            land,
            median,
            lamp,
            lamps,
            still,
            around,
            luma,
            chroma,
            attach,
            hurried,
            gl,
            egl,
            display,
            context,
            device,
        })
    }

    pub fn is_hurried(&self) -> bool {
        self.hurried
    }

    pub fn renderer(&self) -> String {
        // SAFETY: plain query on the current context.
        unsafe { self.gl.get_parameter_string(glow::RENDERER) }
    }

    /// Prepares everything that depends on the size of the picture.
    fn resize(&mut self, size: (u32, u32), modifier: u64) -> Result<(), String> {
        if self.size == size && self.layout == Some(modifier) {
            return Ok(());
        }
        self.forget();
        self.release_surfaces();
        self.size = size;
        self.layout = Some(modifier);
        let (width, height) = (size.0 as i32, size.1 as i32);
        for index in 0..2 {
            for level in 0..LEVELS {
                let half = 4 << level;
                let size = ((width + half - 1) / half, (height + half - 1) / half);
                let surface = self.surface(size, glow::R8)?;
                self.pictures[index].levels.push(surface);
                let surface = self.surface(size, glow::RG8)?;
                self.pictures[index].lamps.push(surface);
            }
        }
        // The finest movement has one vector for every 8x8 pixels.
        for level in 0..LEVELS {
            let size = self.pictures[0].levels[level.max(1)].size;
            let surface = self.surface(size, glow::RGBA16F)?;
            self.fields.push(surface);
        }
        let landed = self.surface(self.fields[0].size, glow::RGBA16F)?;
        self.landed = Some(landed);
        // SAFETY: plain creation; the frame of `landed` is still bound.
        unsafe {
            let depth = self.gl.create_renderbuffer()?;
            self.depth = Some(depth);
            self.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
            self.gl.renderbuffer_storage(
                glow::RENDERBUFFER,
                glow::DEPTH_COMPONENT16,
                landed.size.0,
                landed.size.1,
            );
            self.gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth),
            );
        }
        for index in 0..2 {
            let surface = self.surface(self.fields[0].size, glow::RGBA16F)?;
            self.clear(surface);
            self.settled.0[index] = Some(surface);
            // Whole cells of 8x8 pixels.
            let surface = self.surface((width / 8, height / 8), glow::RGBA8)?;
            self.clear(surface);
            self.fixed.0[index] = Some(surface);
        }
        self.written = Some(self.surface((width / 8, height / 8), glow::RGBA8)?);
        self.change = Some(self.surface(CHANGE_SIZE, glow::RGBA8)?);
        for _ in 0..OUTPUTS {
            let output = self.output(size, modifier)?;
            self.outputs.push(output);
        }
        Ok(())
    }

    fn release_surfaces(&mut self) {
        let mut surfaces: Vec<Surface> = std::mem::take(&mut self.fields);
        surfaces.extend(self.landed.take());
        if let Some(depth) = self.depth.take() {
            // SAFETY: created on this context and dropped only here.
            unsafe { self.gl.delete_renderbuffer(depth) };
        }
        surfaces.extend(self.change.take());
        surfaces.extend(self.written.take());
        for slot in self.settled.0.iter_mut().chain(&mut self.fixed.0) {
            surfaces.extend(slot.take());
        }
        for picture in &mut self.pictures {
            surfaces.append(&mut picture.levels);
            surfaces.append(&mut picture.lamps);
        }
        for output in self.outputs.drain(..) {
            surfaces.extend([output.luma, output.chroma]);
            for image in output.images {
                let _ = self.egl.destroy_image(self.display, image);
            }
        }
        for surface in surfaces {
            // SAFETY: created on this context and dropped only here.
            unsafe {
                self.gl.delete_framebuffer(surface.target);
                self.gl.delete_texture(surface.texture);
            }
        }
    }

    fn texture(&self) -> Result<glow::Texture, String> {
        // SAFETY: plain creation on the current context.
        unsafe {
            let texture = self.gl.create_texture()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
            }
            Ok(texture)
        }
    }

    fn surface(&self, size: (i32, i32), format: u32) -> Result<Surface, String> {
        let texture = self.texture()?;
        // SAFETY: the texture was just bound.
        unsafe {
            self.gl
                .tex_storage_2d(glow::TEXTURE_2D, 1, format, size.0, size.1);
        }
        self.drawable(texture, size)
    }

    fn drawable(&self, texture: glow::Texture, size: (i32, i32)) -> Result<Surface, String> {
        // SAFETY: plain creation on the current context.
        unsafe {
            let target = self.gl.create_framebuffer()?;
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let status = self.gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("cannot draw on that memory ({status:#x})"));
            }
            Ok(Surface {
                texture,
                target,
                size,
            })
        }
    }

    fn clear(&self, surface: Surface) {
        // SAFETY: the surface belongs to the current context.
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(surface.target));
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    /// Makes shared memory look like a texture, without copying it.
    fn import(
        &self,
        size: (u32, u32),
        fourcc: u32,
        plane: (RawFd, u32, u32),
        modifier: u64,
    ) -> Result<(glow::Texture, egl::Image), String> {
        let (fd, offset, stride) = plane;
        let attributes = [
            egl::WIDTH as usize,
            size.0 as usize,
            egl::HEIGHT as usize,
            size.1 as usize,
            EGL_DRM_FOURCC,
            fourcc as usize,
            EGL_PLANE_FD,
            fd as usize,
            EGL_PLANE_OFFSET,
            offset as usize,
            EGL_PLANE_PITCH,
            stride as usize,
            EGL_PLANE_MODIFIER_LOW,
            (modifier & 0xffff_ffff) as usize,
            EGL_PLANE_MODIFIER_HIGH,
            (modifier >> 32) as usize,
            egl::ATTRIB_NONE,
        ];
        // SAFETY: both constants are the documented "none" handles.
        let (no_context, no_buffer) = unsafe {
            (
                egl::Context::from_ptr(egl::NO_CONTEXT),
                egl::ClientBuffer::from_ptr(std::ptr::null_mut()),
            )
        };
        let image = self
            .egl
            .create_image(
                self.display,
                no_context,
                EGL_LINUX_DMA_BUF,
                no_buffer,
                &attributes,
            )
            .map_err(|err| format!("cannot read the picture: {err}"))?;
        let texture = self.texture()?;
        // SAFETY: the texture is bound and the image was just created.
        unsafe { (self.attach)(glow::TEXTURE_2D, image.as_ptr()) };
        Ok((texture, image))
    }

    fn output(&self, size: (u32, u32), modifier: u64) -> Result<Output, String> {
        // Whole tiles, so the colours can start right below the brightness.
        let rows = size.1.next_multiple_of(64);
        let memory = self
            .device
            .bytes(size.0, rows + size.1.div_ceil(2), modifier)?;
        let chroma_offset = memory.stride * rows;
        let fd = memory.fd.as_raw_fd();
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        let (luma, first) = self.import(size, gbm::R8, (fd, 0, memory.stride), memory.modifier)?;
        let (chroma, second) = self.import(
            half,
            gbm::GR88,
            (fd, chroma_offset, memory.stride),
            memory.modifier,
        )?;
        Ok(Output {
            luma: self.drawable(luma, (size.0 as i32, size.1 as i32))?,
            chroma: self.drawable(chroma, (half.0 as i32, half.1 as i32))?,
            images: [first, second],
            chroma_offset,
            memory: Arc::new(memory),
        })
    }

    /// Takes a picture as the newest one; the newest until now becomes the
    /// first of the pair.
    pub fn push(&mut self, frame: &VideoFrame) -> Result<(), String> {
        let FramePixels::Dmabuf(pixels) = &frame.pixels else {
            return Err("the picture is not on the graphics card".to_string());
        };
        let [luma, chroma] = pixels.planes[..] else {
            return Err("unexpected picture layout".to_string());
        };
        self.resize((frame.width, frame.height), pixels.modifier)?;
        let size = (frame.width, frame.height);
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        let of = |plane: DmabufPlane| (plane.fd, plane.offset, plane.stride);
        let first = self.import(size, gbm::R8, of(luma), pixels.modifier)?;
        let second = self.import(half, gbm::GR88, of(chroma), pixels.modifier)?;
        self.pictures.swap(0, 1);
        self.release_picture(1);
        let plane = |(texture, image)| {
            Some(Plane {
                texture,
                image: Some(image),
            })
        };
        self.pictures[1].luma = plane(first);
        self.pictures[1].chroma = plane(second);
        self.pictures[1].frame = Some(frame.clone());
        self.pictures[1].lit = false;
        self.reduce();
        Ok(())
    }

    fn release_picture(&mut self, index: usize) {
        let picture = &mut self.pictures[index];
        picture.frame = None;
        for plane in [picture.luma.take(), picture.chroma.take()]
            .into_iter()
            .flatten()
        {
            // SAFETY: created on this context and dropped only here.
            unsafe { self.gl.delete_texture(plane.texture) };
            if let Some(image) = plane.image {
                let _ = self.egl.destroy_image(self.display, image);
            }
        }
    }

    pub fn forget(&mut self) {
        self.release_picture(0);
        self.release_picture(1);
    }

    fn draw(
        &self,
        pass: &Pass,
        target: Surface,
        textures: &[(&str, glow::Texture)],
        values: &[(&str, &[f32])],
    ) {
        self.draw_shape(pass, target, textures, values, (glow::TRIANGLES, 3));
    }

    fn draw_shape(
        &self,
        pass: &Pass,
        target: Surface,
        textures: &[(&str, glow::Texture)],
        values: &[(&str, &[f32])],
        (shape, corners): (u32, i32),
    ) {
        // SAFETY: every object belongs to the current context.
        unsafe {
            let gl = &self.gl;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.target));
            gl.viewport(0, 0, target.size.0, target.size.1);
            gl.use_program(Some(pass.program));
            for (unit, (name, texture)) in (0..).zip(textures) {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, Some(*texture));
                let place = gl.get_uniform_location(pass.program, name);
                gl.uniform_1_i32(place.as_ref(), unit as i32);
            }
            let size = [target.size.0 as f32, target.size.1 as f32];
            let place = gl.get_uniform_location(pass.program, "target");
            gl.uniform_2_f32_slice(place.as_ref(), &size);
            for (name, value) in values {
                let place = gl.get_uniform_location(pass.program, name);
                match value.len() {
                    1 => gl.uniform_1_f32_slice(place.as_ref(), value),
                    _ => gl.uniform_2_f32_slice(place.as_ref(), value),
                }
            }
            #[cfg(feature = "preview")]
            let started = std::env::var_os("SMOOTH_TIMES").map(|_| {
                gl.finish();
                std::time::Instant::now()
            });
            gl.draw_arrays(shape, 0, corners);
            #[cfg(feature = "preview")]
            if let Some(started) = started {
                gl.finish();
                let spent = started.elapsed().as_secs_f64() * 1000.0;
                eprintln!(
                    "PASS {:?} {}x{} {spent:.2}",
                    pass.program, target.size.0, target.size.1
                );
            }
            gl.active_texture(glow::TEXTURE0);
        }
    }

    fn reduce(&self) {
        let picture = &self.pictures[1];
        let Some(luma) = &picture.luma else {
            return;
        };
        self.draw(
            &self.quarter,
            picture.levels[0],
            &[("image", luma.texture)],
            &[],
        );
        for pair in picture.levels.windows(2) {
            self.draw(&self.copy, pair[1], &[("image", pair[0].texture)], &[]);
        }
    }

    fn find_lamps(&mut self, index: usize) {
        let picture = &self.pictures[index];
        if picture.lit {
            return;
        }
        for (level, target) in picture.lamps.iter().enumerate() {
            let image = ("image", picture.levels[level].texture);
            match level.checked_sub(1) {
                None => {
                    let around = ("around", picture.levels[LEVELS - 1].texture);
                    self.draw(&self.lamp, *target, &[image, around], &[]);
                }
                Some(finer) => {
                    let finer = ("finer", picture.lamps[finer].texture);
                    self.draw(&self.lamps, *target, &[image, finer], &[]);
                }
            }
        }
        self.pictures[index].lit = true;
    }

    /// Compares the last two pictures. Waits for the graphics card.
    pub fn change(&self) -> Option<Change> {
        let target = self.change?;
        self.pictures[0].luma.as_ref()?;
        let level = |index: usize| self.pictures[index].levels[1].texture;
        self.draw(
            &self.changes,
            target,
            &[("first", level(0)), ("second", level(1))],
            &[],
        );
        let bytes = self.read_areas();
        let areas = bytes.len() as f32 / 4.0;
        let average = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|area| f32::from(area[0]) / 8.0)
            .sum::<f32>()
            / areas;
        // Four steps of brightness at the very least, scaled by the shader.
        let moved = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|area| area[1] >= 16)
            .count();
        Some(Change {
            average,
            area: moved as f32 / areas,
        })
    }

    /// How much still differs, out of 255, after following every movement: a lot
    /// if they are two scenes. Waits for the graphics card.
    pub fn leftover(&self) -> Option<f32> {
        let (target, settled) = (self.change?, self.settled.0[1]?);
        self.draw(&self.leftovers, target, &[("guess", settled.texture)], &[]);
        let bytes = self.read_areas();
        let total: f32 = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|area| f32::from(area[0]))
            .sum();
        Some(total / (bytes.len() as f32 / 4.0) / 4.0)
    }

    /// Reads the small surface that was just drawn.
    fn read_areas(&self) -> Vec<u8> {
        let (width, height) = CHANGE_SIZE;
        let mut bytes = vec![0u8; (width * height * 4) as usize];
        // SAFETY: the buffer has the size of the surface, still bound.
        unsafe {
            self.gl.read_pixels(
                0,
                0,
                width,
                height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut bytes)),
            );
        }
        bytes
    }

    /// Draws the picture between the last two at a moment from 0 to 1. The
    /// movement has to be followed before.
    pub fn between(&self, moment: f32) -> Result<VideoFrame, String> {
        let free = self.free_output()?;
        self.draw_between(&self.outputs[free], moment)?;
        // The picture must be finished before anybody shows it.
        self.finish();
        let output = &self.outputs[free];
        let model = self.pictures[1].frame.as_ref().ok_or("no picture")?;
        let FramePixels::Dmabuf(pixels) = &model.pixels else {
            return Err("the picture is not on the graphics card".to_string());
        };
        let fd = output.memory.fd.as_raw_fd();
        let stride = output.memory.stride;
        Ok(VideoFrame {
            width: model.width,
            height: model.height,
            pixels: FramePixels::Dmabuf(DmabufFrame {
                fourcc: pixels.fourcc,
                modifier: output.memory.modifier,
                planes: vec![
                    DmabufPlane {
                        fd,
                        offset: 0,
                        stride,
                    },
                    DmabufPlane {
                        fd,
                        offset: output.chroma_offset,
                        stride,
                    },
                ],
                bt601: pixels.bt601,
                full_range: pixels.full_range,
                owner: Owner::new(output.memory.clone()),
            }),
            arrived: model.arrived,
            made: model.made,
            number: model.number,
            in_turn: true,
        })
    }

    /// An output nobody is showing.
    fn free_output(&self) -> Result<usize, String> {
        self.outputs
            .iter()
            .position(|output| Arc::strong_count(&output.memory) == 1)
            .ok_or_else(|| "every picture is still on screen".to_string())
    }

    pub fn finish(&self) {
        // SAFETY: plain call on the current context.
        unsafe { self.gl.finish() };
    }

    /// Finds out how everything moved between the last two pictures.
    pub fn follow(&mut self) -> Result<(), String> {
        if self.pictures.iter().any(|picture| picture.luma.is_none()) {
            return Err("two pictures are needed".to_string());
        }
        self.find_lamps(0);
        self.find_lamps(1);
        let full = [self.size.0 as f32, self.size.1 as f32];
        let [Some(settled), Some(past)] = self.settled.0 else {
            return Err("not prepared".to_string());
        };
        let landed = self.landed.ok_or("not prepared")?;
        let mut guess = past;
        for level in (0..LEVELS).rev() {
            let coarse = level == LEVELS - 1;
            let unit = [(4 << level) as f32];
            let smoothness = [if coarse { 0.15 } else { 0.25 }];
            if level == 0 {
                self.land(guess, landed, &full);
                guess = landed;
            }
            self.draw(
                match level {
                    0 => &self.touch,
                    _ if coarse => &self.coarse,
                    _ => &self.refine,
                },
                self.fields[level],
                &[
                    ("first", self.pictures[0].lamps[level].texture),
                    ("second", self.pictures[1].lamps[level].texture),
                    ("guess", guess.texture),
                    ("past", past.texture),
                ],
                &[
                    ("full", &full),
                    ("unit", &unit),
                    ("smoothness", &smoothness),
                ],
            );
            guess = self.fields[level];
        }
        self.draw(&self.median, settled, &[("guess", guess.texture)], &[]);
        self.settled.0.swap(0, 1);
        self.find_text()
    }

    /// Takes the movement of what arrived to where it was halfway.
    fn land(&self, arrived: Surface, landed: Surface, full: &[f32]) {
        let textures = [("arrived", arrived.texture)];
        self.draw(&self.gaps, landed, &textures, &[("full", full)]);
        // SAFETY: plain state of the current context, left as it was.
        unsafe {
            self.gl.enable(glow::DEPTH_TEST);
            self.gl.clear_depth_f32(1.0);
            self.gl.clear(glow::DEPTH_BUFFER_BIT);
        }
        let blocks = arrived.size.0 * arrived.size.1;
        let points = (glow::POINTS, blocks);
        self.draw_shape(&self.land, landed, &textures, &[("full", full)], points);
        // SAFETY: as above.
        unsafe { self.gl.disable(glow::DEPTH_TEST) };
    }

    fn find_text(&mut self) -> Result<(), String> {
        let [Some(first), Some(second)] = [0, 1].map(|index| self.pictures[index].luma.as_ref())
        else {
            return Err("two pictures are needed".to_string());
        };
        let ([Some(fixed), Some(past)], Some(written)) = (self.fixed.0, self.written) else {
            return Err("not prepared".to_string());
        };
        let full = [self.size.0 as f32, self.size.1 as f32];
        self.draw(
            &self.still,
            fixed,
            &[
                ("first", first.texture),
                ("second", second.texture),
                ("past", past.texture),
            ],
            &[("full", &full)],
        );
        self.draw(&self.around, written, &[("image", fixed.texture)], &[]);
        self.fixed.0.swap(0, 1);
        Ok(())
    }

    fn draw_between(&self, output: &Output, moment: f32) -> Result<(), String> {
        let planes = |picture: &Picture| {
            let luma = picture.luma.as_ref()?.texture;
            Some((luma, picture.chroma.as_ref()?.texture))
        };
        let (Some(first), Some(second)) = (planes(&self.pictures[0]), planes(&self.pictures[1]))
        else {
            return Err("two pictures are needed".to_string());
        };
        // The last one found, as the two take turns.
        let settled = self.settled.0[1].ok_or("not prepared")?;
        let written = self.written.ok_or("not prepared")?;
        let full = [self.size.0 as f32, self.size.1 as f32];
        let moment = [moment];
        let values: [(&str, &[f32]); 2] = [("full", &full), ("moment", &moment)];
        let shared = [
            ("first", first.0),
            ("second", second.0),
            ("guess", settled.texture),
            ("written", written.texture),
            ("first_chroma", first.1),
            ("second_chroma", second.1),
        ];
        self.draw(&self.luma, output.luma, &shared[..4], &values);
        self.draw(&self.chroma, output.chroma, &shared, &values);
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.forget();
        self.release_surfaces();
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

impl Picture {
    fn empty() -> Self {
        Self {
            luma: None,
            chroma: None,
            levels: Vec::new(),
            lamps: Vec::new(),
            lit: false,
            frame: None,
        }
    }
}

impl Pass {
    fn new(gl: &glow::Context, defines: &str, body: &str) -> Result<Self, String> {
        Self::with_vertices(gl, defines, SCREEN, body)
    }

    fn with_vertices(
        gl: &glow::Context,
        defines: &str,
        vertices: &str,
        body: &str,
    ) -> Result<Self, String> {
        // SAFETY: plain creation on the current context.
        unsafe {
            let program = gl.create_program()?;
            let sources = [
                (glow::VERTEX_SHADER, format!("{COMMON}{defines}{vertices}")),
                (glow::FRAGMENT_SHADER, format!("{COMMON}{defines}{body}")),
            ];
            for (kind, source) in sources {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, &source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            Ok(Self { program })
        }
    }
}

/// Loads and reads plain pictures, to measure the engine with known videos.
#[cfg(feature = "preview")]
impl Engine {
    pub fn upload(
        &mut self,
        size: (u32, u32),
        modifier: u64,
        luma: &[u8],
        chroma: &[u8],
    ) -> Result<VideoFrame, String> {
        let output = self.output(size, modifier)?;
        let parts = [
            (output.luma, glow::R8, glow::RED, luma),
            (output.chroma, glow::RG8, glow::RG, chroma),
        ];
        for (surface, stored, format, bytes) in parts {
            let texture = self.texture()?;
            // SAFETY: the slices hold exactly one plane of that size.
            unsafe {
                self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                self.gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    stored as i32,
                    surface.size.0,
                    surface.size.1,
                    0,
                    format,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(bytes)),
                );
            }
            self.draw(&self.copy, surface, &[("image", texture)], &[]);
            // SAFETY: created just above.
            unsafe { self.gl.delete_texture(texture) };
        }
        self.finish();
        let fd = output.memory.fd.as_raw_fd();
        let stride = output.memory.stride;
        Ok(VideoFrame {
            width: size.0,
            height: size.1,
            pixels: FramePixels::Dmabuf(DmabufFrame {
                fourcc: u32::from_le_bytes(*b"NV12"),
                modifier: output.memory.modifier,
                planes: vec![
                    DmabufPlane {
                        fd,
                        offset: 0,
                        stride,
                    },
                    DmabufPlane {
                        fd,
                        offset: output.chroma_offset,
                        stride,
                    },
                ],
                bt601: false,
                full_range: false,
                owner: Owner::new(output.memory.clone()),
            }),
            arrived: None,
            number: 0,
            made: None,
            in_turn: false,
        })
    }

    pub fn download(&self, frame: &VideoFrame) -> Result<(Vec<u8>, Vec<u8>), String> {
        let FramePixels::Dmabuf(pixels) = &frame.pixels else {
            return Err("not on the graphics card".to_string());
        };
        let half = (frame.width.div_ceil(2), frame.height.div_ceil(2));
        let mut planes = Vec::new();
        for (index, size, fourcc) in [
            (0, (frame.width, frame.height), gbm::R8),
            (1, half, gbm::GR88),
        ] {
            let plane = pixels.planes[index];
            let from = (plane.fd, plane.offset, plane.stride);
            let (texture, _) = self.import(size, fourcc, from, pixels.modifier)?;
            let size = (size.0 as i32, size.1 as i32);
            let surface = self.drawable(texture, size)?;
            let mut bytes = vec![0u8; (size.0 * size.1 * 4) as usize];
            // SAFETY: the buffer has the size of the surface, still bound.
            unsafe {
                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(surface.target));
                self.gl.read_pixels(
                    0,
                    0,
                    size.0,
                    size.1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut bytes)),
                );
                self.gl.delete_framebuffer(surface.target);
                self.gl.delete_texture(texture);
            }
            let keep = index + 1;
            planes.push(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|pixel| pixel[..keep].iter().copied())
                    .collect::<Vec<u8>>(),
            );
        }
        let chroma = planes.pop().unwrap_or_default();
        Ok((planes.pop().unwrap_or_default(), chroma))
    }
}
