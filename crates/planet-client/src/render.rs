//! One window over a scene, shared by every client format.
//!
//! The two client binaries differ in where their text comes from — a mounted package's label nodes,
//! or an XML window definition lowered to lines — and not in how a window is opened, cleared and
//! drawn. That part lives here once, so the formats cannot drift apart in the thing they are being
//! compared on.
//!
//! This is also the one device path in the client. It draws two passes into the same surface: the
//! frame's draw batch as coloured instances, then the scene's text over it. Everything the batch pass
//! is handed is produced by [`crate::present`], which owns no device and is proved by a headless test;
//! the upload and the draw below are the part only a real adapter can exercise, so they are run by
//! hand and never claimed as witnessed by this repository's tests.
//!
//! Nothing here reads a package, a frame or a surface: the scene arrives already adopted.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use glyphon::{
    Attrs, Buffer, Cache, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache,
    Resolution, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use pollster::block_on;
use winit::application::ApplicationHandler;
use crate::font::CELL_H;
use crate::input::{Button, Event, Key, Router};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase as WinitTouchPhase, WindowEvent};
use winit::keyboard::{Key as LogicalKey, NamedKey};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use planet_package::cadence::TickStream;
use planet_package::program::Program;
use planet_package::CellFrame;

use crate::batch::Quad;
use crate::playback::{Advance, Score};
use crate::present::{self, Instance};

/// The quad pass: one instance is a clip-space rectangle and its colour, six vertices each.
const QUAD_SHADER: &str = r#"
struct Instance {
    @location(0) rect: vec4<f32>,
    @location(1) colour: vec4<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) colour: vec4<f32>,
};

@vertex
fn vertex(@builtin(vertex_index) index: u32, instance: Instance) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index];
    var out: VertexOut;
    out.position = vec4<f32>(
        instance.rect.x + corner.x * instance.rect.z,
        instance.rect.y + corner.y * instance.rect.w,
        0.0,
        1.0,
    );
    out.colour = instance.colour;
    return out;
}

@fragment
fn fragment(in: VertexOut) -> @location(0) vec4<f32> {
    return in.colour;
}
"#;


/// What a window shows: a title and the lines beneath it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scene {
    pub title: String,
    pub lines: Vec<String>,
}

impl Scene {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Scene {
        Scene {
            title: title.into(),
            lines,
        }
    }

    pub fn body(&self) -> String {
        format!("{}\n{}", self.title, self.lines.join("\n"))
    }
}

/// One carried frame as the window draws it: the frame's id and the batch it plans.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameBatch {
    /// The frame document's id, as the package named it.
    pub id: String,
    /// The frame's draw batch, in picture pixels.
    pub quads: Vec<Quad>,
    /// One textured rectangle per `texel` row: the frame's sprites, by texture reference.
    pub sprites: Vec<crate::batch::Sprite>,
    /// The frame's carried bitmap blocks, in artifact order — the texture array's layers.
    pub bitmaps: Vec<planet_package::texels::Texels>,
}

/// **The frame plan: one carried frame in, its batch out.** The loader plans a frame when a tick
/// first lands on it, not all of them at startup: a package may carry any number of frames, a full
/// game far more than a movie's first dozen, and the loader serves whichever the tick asks for —
/// wrapping over the carried length, so every tick has a frame. Nothing here invents one between
/// carried frames.
pub type FramePlan = Box<dyn FnMut(&CellFrame) -> Result<FrameBatch, String>>;

/// **One loaded movie, as the loop needs it.** A run swaps this whole value when a file is dropped:
/// the scene, the carried frames, the plan that draws one, the rate, the programs the code lane
/// executes and the score, replaced together so no field can describe a different movie than another.
pub struct Loaded {
    pub scene: Scene,
    /// The single-picture batch, for a run with no carried frames.
    pub quads: Vec<Quad>,
    pub carried: Vec<CellFrame>,
    pub plan: Option<FramePlan>,
    pub fps: f32,
    pub programs: Vec<Program>,
    pub router: Option<Router>,
    pub score: Option<Score>,
}

struct State {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    font_system: FontSystem,
    cache: SwashCache,
    atlas_cache: Cache,
    atlas: TextAtlas,
    renderer: TextRenderer,
    viewport: Viewport,
    buffer: Buffer,
    /// The frame's batch, in picture pixels, kept so a resize can project it again.
    quads: Vec<Quad>,
    quad_pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    instance_count: u32,
    instance_capacity: u64,
    /// The sprite pass: texture array, sampler and instances, owned in one place.
    sprites: crate::sprite::SpritePass,
}

impl State {
    fn new(window: Arc<Window>, body: String, quads: Vec<Quad>) -> State {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
        let surface = instance.create_surface(window.clone()).expect("a surface");
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::default(),
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .expect("an adapter");
        let (device, queue) =
            block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .expect("a device");
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats[0];
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let mut font_system = FontSystem::new();
        let mut buffer = Buffer::new(&mut font_system, Metrics::new(16.0, 22.0));
        buffer.set_size(
            &mut font_system,
            Some(config.width as f32 - 24.0),
            Some(config.height as f32 - 24.0),
        );
        buffer.set_text(
            &mut font_system,
            &body,
            Attrs::new().family(Family::SansSerif),
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut font_system, false);
        let cache = SwashCache::new();
        let atlas_cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &atlas_cache);
        viewport.update(
            &queue,
            Resolution {
                width: config.width,
                height: config.height,
            },
        );
        let mut atlas = TextAtlas::new(&device, &queue, &atlas_cache, format);
        let renderer =
            TextRenderer::new(&mut atlas, &device, wgpu::MultisampleState::default(), None);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quads"),
            source: wgpu::ShaderSource::Wgsl(QUAD_SHADER.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quads"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let quad_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quads"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vertex",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: Instance::STRIDE as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 16,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fragment",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let initial = present::bytes(&present::instances(
            &quads,
            (config.width, config.height),
        ));
        let capacity = (initial.len().max(Instance::STRIDE as usize)) as u64;
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad instances"),
            size: capacity,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !initial.is_empty() {
            queue.write_buffer(&instances, 0, &initial);
        }

        let sprites = crate::sprite::SpritePass::new(&device, format);

        State {
            window,
            surface,
            device,
            queue,
            config,
            font_system,
            cache,
            atlas_cache,
            atlas,
            renderer,
            viewport,
            buffer,
            quads,
            quad_pipeline,
            instances,
            instance_count: (initial.len() / Instance::STRIDE as usize) as u32,
            instance_capacity: capacity,
            sprites,
        }
    }

    /// Project the batch for the current surface size and hand it to the device.
    fn upload(&mut self) {
        let bytes = present::bytes(&present::instances(
            &self.quads,
            (self.config.width, self.config.height),
        ));
        self.instance_count = (bytes.len() / Instance::STRIDE as usize) as u32;
        if bytes.is_empty() {
            return;
        }
        if bytes.len() as u64 > self.instance_capacity {
            self.instances = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("quad instances"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instance_capacity = bytes.len() as u64;
        }
        self.queue.write_buffer(&self.instances, 0, &bytes);
        self.sprites
            .set_viewport(&self.queue, (self.config.width, self.config.height));
    }

    /// Hand the frame's carried bitmaps to the GPU as one texture array. Each block is a layer
    /// padded to the largest block's size; uv covers only the block, so padding is never sampled.
    fn set_sprites(
        &mut self,
        sprites: Vec<crate::batch::Sprite>,
        bitmaps: Vec<planet_package::texels::Texels>,
    ) {
        let viewport = (self.config.width, self.config.height);
        self.sprites
            .set(&self.device, &self.queue, sprites, bitmaps, viewport);
    }

    /// Swap the drawn frame, keeping the device and the pipeline: the picture changes, the window
    /// does not. The cost is one upload, and the draw pass is already per frame.
    fn set_frame(&mut self, quads: Vec<Quad>) {
        self.quads = quads;
        self.upload();
    }

    /// **Swap the text the window shows**, for a movie that replaced the one before it. The buffer is
    /// re-shaped at the surface's own size, exactly as it was when the window opened.
    fn set_body(&mut self, body: &str) {
        self.buffer.set_text(
            &mut self.font_system,
            body,
            Attrs::new().family(Family::SansSerif),
            Shaping::Advanced,
        );
        self.buffer.shape_until_scroll(&mut self.font_system, false);
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.buffer.set_size(
            &mut self.font_system,
            Some(width as f32 - 24.0),
            Some(height as f32 - 24.0),
        );
        self.buffer.shape_until_scroll(&mut self.font_system, false);
        self.viewport.update(
            &self.queue,
            Resolution { width, height },
        );
        self.upload();
    }

    fn render(&mut self) -> Result<(), wgpu::SurfaceError> {
        let frame = self.surface.get_current_texture()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        // **The text pass draws an empty body.** The run's record (root, package, frames, programs)
        // stays on the debug console; the window is the movie. Nothing is filtered here, because
        // nothing is drawn: a glyph column cannot come from an empty buffer, and the margin
        // artefacts a capture shows are the desktop behind the window border.
        self.renderer
            .prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                [TextArea {
                    buffer: &self.buffer,
                    left: 12.0,
                    top: 12.0,
                    scale: 1.0,
                    bounds: TextBounds {
                        left: 0,
                        top: 0,
                        right: self.config.width as i32,
                        bottom: self.config.height as i32,
                    },
                    default_color: TextColor::rgb(230, 232, 240),
                    custom_glyphs: &[],
                }],
                &mut self.cache,
            )
            .expect("text prepared");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("window"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.07,
                            g: 0.08,
                            b: 0.10,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            // The picture first, in the batch's own order, then the text over it.
            if self.instance_count > 0 {
                pass.set_pipeline(&self.quad_pipeline);
                pass.set_vertex_buffer(0, self.instances.slice(..));
                pass.draw(0..6, 0..self.instance_count);
            }
            // The sprites sample the frame's carried bitmaps; no pixel was baked for them.
            self.sprites.draw(&mut pass);
            self.renderer
                .render(&self.atlas, &self.viewport, &mut pass)
                .expect("text drawn");
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        Ok(())
    }
}

/// **A tick trace, when the run names one.** The debug console is a window, not a pipe, so a harness
/// cannot read what the loop printed. `PLANET_TRACE` names a file the loop appends one line to per
/// shown tick: the tick, the frame it landed on, and the quads the plan produced for it.
fn trace(line: &str) {
    let Some(path) = std::env::var_os("PLANET_TRACE") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

struct App {
    scene: Scene,
    quads: Vec<Quad>,
    state: Option<State>,
    router: Option<Router>,
    /// **Every carried frame, in the order the package advances them**, and the plan that turns one
    /// into a batch on demand. Empty for a single-picture run.
    carried: Vec<CellFrame>,
    plan: Option<FramePlan>,
    /// **The cadence, owned by the package layer.** Elapsed nanoseconds in, exact movie ticks out,
    /// at the source's own frame rate.
    stream: TickStream,
    /// **The script driver**: the code lane's execution, run on the tick the clock earned before any
    /// picture is chosen. With no admitted program it hands back the clock's own tick and states that
    /// the tick was not scripted, rather than inventing a goto, a stop or a sound to fill the gap.
    script: crate::script::Driver,
    /// **The score: a carried frame's sounds, started on the tick that shows it.** `None` for a run
    /// with no carried frames, which is a picture and not a movie.
    score: Option<Score>,
    /// The carried frame currently uploaded, so a tick that lands on the same frame costs no upload
    /// and no plan.
    shown: usize,
    /// The movie frame last reported as not carried, so a hold is named once per movie frame rather
    /// than once per displayed frame.
    held: Option<u32>,
    /// The movie frame the timeline is on. It advances one frame per movie tick while the timeline
    /// plays, and it holds on the last frame the movie declares: a loop is a `goto` the movie's own
    /// script states, never a wrap this client invents by counting ticks modulo the frame count.
    frame: u64,
    /// The movie tick the frame count was last advanced from.
    last_frame_tick: Option<u64>,
    /// When the previous opportunity was offered.
    last: std::time::Instant,
    /// Opportunities offered, printed so a run can show the stream rate independently of the tick.
    draws: u64,
    /// **The drop handler**, when this run has one: a dropped file goes here and answers a whole
    /// loaded movie. `None` is a run that refuses a drop by name instead of ignoring it.
    on_drop: Option<Box<dyn Fn(&Path) -> Result<Loaded, String>>>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title(format!("{} — planet client", self.scene.title))
                        .with_inner_size(winit::dpi::LogicalSize::new(960.0, 640.0)),
                )
                .expect("a window"),
        );
        // **The window shows the movie, not the client's own listing.** The scene's lines are the
        // run's record (root, package, frames, programs) and they stay on the debug console; the
        // body handed to the text pass is empty so the picture is the page, not a description of it.
        self.state = Some(State::new(
            window.clone(),
            String::new(),
            self.quads.clone(),
        ));
        // **The first frame is planned, the rest when a tick asks for them.** A full game carries
        // many more frames than a movie's first dozen; planning them all at startup would spend the
        // loader's time on pictures the run may never reach.
        if let (Some(plan), Some(frame)) = (self.plan.as_mut(), self.carried.first()) {
            match plan(frame) {
                Ok(batch) => {
                    if let Some(state) = self.state.as_mut() {
                        state.set_sprites(batch.sprites, batch.bitmaps);
                        state.set_frame(batch.quads);
                    }
                    self.shown = 0;
                }
                Err(why) => eprintln!("frame {} not planned: {why}", frame.id),
            }
        }
        self.last = std::time::Instant::now();
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.route(&event);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(state) = self.state.as_mut() {
                    state.resize(size.width, size.height);
                    state.window.request_redraw();
                }
            }
            // **A dropped file is a whole movie, not a texture.** The handler imports and loads it,
            // and the answer replaces every field the loop reads together.
            WindowEvent::DroppedFile(path) => self.dropped(path),
            WindowEvent::HoveredFile(path) => {
                eprintln!("drop ready {}", path.display());
            }
            WindowEvent::HoveredFileCancelled => eprintln!("drop cancelled"),
            WindowEvent::RedrawRequested => {
                // **One tick opportunity, as fast as the process is scheduled.** Nothing here waits
                // for a frame rate: the loop runs until the compositor or the scheduler says stop,
                // and the package manager decides from elapsed time which ticks that opportunity
                // bought. A deprioritised process therefore shows the same ticks late (`dropped`
                // says how many it refused); it never shows them at a slower rate.
                if !self.carried.is_empty() {
                    let now = std::time::Instant::now();
                    let seconds = now.duration_since(self.last);
                    self.last = now;
                    let due = self.stream.offer(seconds.as_nanos());
                    // **The code lane runs before the picture is chosen.** A compiled program may
                    // move the shown tick away from the clock's, stop the timeline, or announce a
                    // sound; the driver is the only path from a program to this loop.
                    let step = self.script.run(due.tick);
                    if !step.sounds.is_empty() {
                        eprintln!("movie tick {} sounds {:?}", step.tick, step.sounds);
                    }
                    let tick = step.tick;
                    let ran: Vec<&str> =
                        due.ran().iter().map(|horizon| horizon.name()).collect();
                    let dropped = self.stream.dropped();
                    let offers = self.stream.opportunities();
                    self.draws += 1;
                    // **The movie's own timeline decides the stage.** The period is the highest
                    // frame order the movie's frames carry - the movie's own numbering, not a count of
                    // what happened to arrive - and a tick lands on the frame the movie gives that
                    // order. A frame the movie names but the package does not carry is held and named
                    // once: the client never substitutes another frame to keep the picture moving.
                    let period = self
                        .carried
                        .iter()
                        .map(|frame| frame.order)
                        .max()
                        .unwrap_or(1)
                        .max(1) as u64;
                    // **The movie's own timeline moves the stage.** The frame advances by the ticks
                    // the timeline earned while playing, a jump backwards in the tick is the script's
                    // own `goto`, and the last frame the movie declares is held: a loop is a `goto`
                    // the movie states, not a modulo the client invents.
                    // **The stage moves when the movie's script moves it, and never on the clock.**
                    // `swf1`'s frames are game states, not an animation: only the file's own actions
                    // decide which one is on screen. A program that ran and decided sets the frame it
                    // went to; with no such decision the timeline stays where it opened, and the
                    // clock earns ticks without touching the picture.
                    if step.programs > 0 {
                        self.frame = step.tick.saturating_add(1);
                    } else if self.last_frame_tick.is_none() {
                        self.frame = 1;
                    }
                    self.last_frame_tick = Some(tick);
                    let movie_frame = self.frame.clamp(1, period) as u32;
                    let found = self
                        .carried
                        .iter()
                        .position(|frame| frame.order == movie_frame);
                    match found {
                        Some(_) => self.held = None,
                        None if self.held != Some(movie_frame) => {
                            self.held = Some(movie_frame);
                            let last = self.carried.len() - 1;
                            eprintln!(
                                "movie frame {movie_frame} of {period} not carried; holding {}",
                                self.carried[self.shown.min(last)].id
                            );
                        }
                        None => {}
                    }
                    let index = found.unwrap_or(self.shown.min(self.carried.len() - 1));
                    if index != self.shown {
                        self.shown = index;
                        // **The frame's own sounds start on the tick that shows it.** The start is
                        // reported with the frame that caused it and with the samples it put into
                        // the channel; no device is opened, so the samples are counted and said so.
                        if let Some(Advance {
                            started: Some(started),
                            played,
                        }) = self.score.as_mut().map(|score| score.advance(tick, index))
                        {
                            if !started.sounds.is_empty() {
                                eprintln!(
                                    "sound_start tick {} frame {} sounds {:?} samples {} device {} played_samples {}",
                                    started.tick,
                                    started.frame,
                                    started.sounds,
                                    started.samples,
                                    Score::DEVICE,
                                    played.samples
                                );
                            }
                        }
                        let plan = self.plan.as_mut();
                        let frame = self.carried.get(index);
                        if let (Some(plan), Some(frame)) = (plan, frame) {
                            match plan(frame) {
                                Ok(batch) => {
                                    eprintln!(
                                        "movie tick {tick} frame {} ran [{}] dropped {dropped} draw {} of {offers} carried {} scripted {} playing {}",
                                        batch.id,
                                        ran.join(","),
                                        self.draws,
                                        self.carried.len(),
                                        step.scripted,
                                        step.playing
                                    );
                                    trace(&format!(
                                        "tick {tick} frame {} quads {} sprites {} bitmaps {}",
                                        batch.id,
                                        batch.quads.len(),
                                        batch.sprites.len(),
                                        batch.bitmaps.len()
                                    ));
                                    if let Some(state) = self.state.as_mut() {
                                        // **The title names the frame being shown**, so a capture of
                                        // the live window states which carried frame it is.
                                        state.window.set_title(&format!(
                                            "{} — {} — planet client",
                                            self.scene.title, batch.id
                                        ));
                                        state.set_sprites(batch.sprites, batch.bitmaps);
                        state.set_frame(batch.quads);
                                    }
                                }
                                Err(why) => {
                                    eprintln!(
                                        "movie tick {tick} frame {} refused: {why}",
                                        frame.id
                                    );
                                    // **A refusal clears the picture.** Leaving the previous frame
                                    // up would still be a picture of something this frame does not
                                    // say, so the surface is emptied and the title names the frame
                                    // the refusal belongs to.
                                    if let Some(state) = self.state.as_mut() {
                                        state.set_sprites(Vec::new(), Vec::new());
                                        state.set_frame(Vec::new());
                                        state.window.set_title(&format!(
                                            "{} — {} — refused",
                                            self.scene.title, frame.id
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                let Some(state) = self.state.as_mut() else {
                    return;
                };
                match state.render() {
                    Ok(()) => state.window.request_redraw(),
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        state.surface.configure(&state.device, &state.config);
                        state.window.request_redraw();
                    }
                    Err(error) => {
                        eprintln!("render: {error}");
                        event_loop.exit();
                    }
                }
            }
            _ => {}
        }
    }
}

impl App {
    /// **Replace the whole movie.** A dropped file's import answers a [`Loaded`], and every field the
    /// loop reads is replaced together so the scene, the frames, the rate, the programs and the score
    /// cannot describe different movies.
    fn install(&mut self, loaded: Loaded) {
        let Loaded {
            scene,
            quads,
            carried,
            plan,
            fps,
            programs,
            router,
            score,
        } = loaded;
        self.scene = scene;
        self.quads = quads;
        self.carried = carried;
        self.plan = plan;
        self.stream = TickStream::at_rate(f64::from(fps));
        self.script = crate::script::Driver::with_programs(programs);
        self.score = score;
        self.router = router;
        self.shown = usize::MAX;
        self.last = std::time::Instant::now();
        let body = String::new();
        if let Some(state) = self.state.as_mut() {
            state.set_body(&body);
            state.set_sprites(Vec::new(), Vec::new());
            state.set_frame(Vec::new());
            state
                .window
                .set_title(&format!("{} — planet client", self.scene.title));
            state.window.request_redraw();
        }
        if let (Some(plan), Some(frame)) = (self.plan.as_mut(), self.carried.first()) {
            match plan(frame) {
                Ok(batch) => {
                    if let Some(state) = self.state.as_mut() {
                        state.set_sprites(batch.sprites, batch.bitmaps);
                        state.set_frame(batch.quads);
                    }
                    self.shown = 0;
                }
                Err(why) => eprintln!("frame {} not planned: {why}", frame.id),
            }
        }
    }

    /// **A dropped file goes to the handler, or is refused by name.** The handler is taken out of the
    /// field for the call so it can answer a `Loaded` that replaces the loop's own state; a refusal
    /// restores it and leaves the playing movie exactly as it was.
    fn dropped(&mut self, path: PathBuf) {
        let Some(handler) = self.on_drop.take() else {
            eprintln!(
                "dropped {} refused drop-unhandled: this run has no importer",
                path.display()
            );
            return;
        };
        let outcome = handler(&path);
        self.on_drop = Some(handler);
        match outcome {
            Ok(loaded) => {
                eprintln!("dropped {} loaded", path.display());
                self.install(loaded);
            }
            Err(reason) => eprintln!("dropped {} refused {reason}", path.display()),
        }
    }

    /// One window event in, one routing decision logged. The router is the same code the headless tests
    /// exercise; this only translates winit's vocabulary into it and prints what came back.
    fn route(&mut self, event: &WindowEvent) {
        let Some(router) = self.router.as_mut() else {
            return;
        };
        let routed = match event {
            WindowEvent::CursorMoved { position, .. } => router.handle(Event::PointerMoved {
                x: position.x.round() as i64,
                y: position.y.round() as i64,
            }),
            WindowEvent::CursorLeft { .. } => router.handle(Event::PointerLeft),
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => Button::Primary,
                    MouseButton::Right => Button::Secondary,
                    MouseButton::Middle => Button::Middle,
                    _ => return,
                };
                match state {
                    ElementState::Pressed => router.handle(Event::PointerPressed { button }),
                    ElementState::Released => router.handle(Event::PointerReleased { button }),
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(_, lines) => *lines as i64,
                    MouseScrollDelta::PixelDelta(at) => (at.y / CELL_H as f64) as i64,
                };
                router.handle(Event::Wheel { delta })
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let Some(key) = logical_key(&event.logical_key) else {
                    return;
                };
                match event.state {
                    ElementState::Pressed => {
                        if let Some(glyph) = event.text.as_ref().and_then(|text| text.chars().next()) {
                            eprintln!("routed {:?}", router.handle(Event::Text(glyph)));
                        }
                        router.handle(Event::KeyPressed(key))
                    }
                    ElementState::Released => router.handle(Event::KeyReleased(key)),
                }
            }
            WindowEvent::Touch(touch) => {
                let x = touch.location.x.round() as i64;
                let y = touch.location.y.round() as i64;
                match touch.phase {
                    WinitTouchPhase::Started => router.handle(Event::TouchDown { id: touch.id, x, y }),
                    WinitTouchPhase::Moved => router.handle(Event::TouchMoved { id: touch.id, x, y }),
                    WinitTouchPhase::Ended | WinitTouchPhase::Cancelled => {
                        router.handle(Event::TouchUp { id: touch.id })
                    }
                }
            }
            _ => return,
        };
        eprintln!("routed {routed:?}");
    }
}

/// The router's key vocabulary, read from the logical key the platform reported.
fn logical_key(key: &LogicalKey) -> Option<Key> {
    match key {
        LogicalKey::Character(text) => text.chars().next().map(Key::Character),
        LogicalKey::Named(named) => Some(match named {
            NamedKey::Enter => Key::Enter,
            NamedKey::Escape => Key::Escape,
            NamedKey::Tab => Key::Tab,
            NamedKey::Space => Key::Space,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::ArrowLeft => Key::ArrowLeft,
            NamedKey::ArrowRight => Key::ArrowRight,
            NamedKey::ArrowUp => Key::ArrowUp,
            NamedKey::ArrowDown => Key::ArrowDown,
            _ => return None,
        }),
        _ => None,
    }
}

/// Open one window over `scene` and run its event loop until the window closes.
pub fn run(scene: Scene) -> Result<(), Box<dyn Error>> {
    run_with_batch(scene, Vec::new())
}

/// Open one window over `scene` and the frame's draw batch, and run until it closes.
///
/// The batch is projected for the surface's own size by [`crate::present`] — twice, once here and
/// again on every resize — so a resize never draws a stale projection.
pub fn run_with_batch(scene: Scene, quads: Vec<Quad>) -> Result<(), Box<dyn Error>> {
    run_app(
        Loaded {
            scene,
            quads,
            carried: Vec::new(),
            plan: None,
            fps: 0.0,
            programs: Vec::new(),
            router: None,
            score: None,
        },
        None,
    )
}

/// **Run the window on the movie's cadence.** `frames` are the carried frames in package order and
/// `fps` is the rate the package declares; the loop offers an opportunity per turn and draws
/// whichever frame the tick selects. Zero frames keeps the single-picture behaviour above.
pub fn run_with_timeline(
    scene: Scene,
    carried: Vec<CellFrame>,
    plan: FramePlan,
    fps: f32,
    router: Option<Router>,
    programs: Vec<Program>,
    score: Option<Score>,
) -> Result<(), Box<dyn Error>> {
    run_app(
        Loaded {
            scene,
            quads: Vec::new(),
            carried,
            plan: Some(plan),
            fps,
            programs,
            router,
            score,
        },
        None,
    )
}

/// **Run the window with a drop handler.** The handler receives the dropped path, imports it and
/// answers a whole [`Loaded`]; the loop replaces every field it reads with that answer, and a refusal
/// leaves the movie that was playing untouched.
pub fn run_with_drops(
    loaded: Loaded,
    on_drop: Box<dyn Fn(&Path) -> Result<Loaded, String>>,
) -> Result<(), Box<dyn Error>> {
    run_app(loaded, Some(on_drop))
}

/// Open one window over `scene`, the frame's draw batch and an input router, and run until it closes.
///
/// The router arrives built from the adopted surface, so this layer still parses nothing and
/// re-measures nothing: it forwards what the platform reports and prints the routed shape.
pub fn run_with_input(
    scene: Scene,
    quads: Vec<Quad>,
    router: Router,
) -> Result<(), Box<dyn Error>> {
    run_app(
        Loaded {
            scene,
            quads,
            carried: Vec::new(),
            plan: None,
            fps: 0.0,
            programs: Vec::new(),
            router: Some(router),
            score: None,
        },
        None,
    )
}

fn run_app(
    loaded: Loaded,
    on_drop: Option<Box<dyn Fn(&Path) -> Result<Loaded, String>>>,
) -> Result<(), Box<dyn Error>> {
    let event_loop = EventLoop::new()?;
    // **Poll, not Wait.** The loop's rate is the process's share of the CPU, not a frame clock: a
    // Wait loop would hand the tick rate to whatever the platform decided to wake on, which is the
    // coupling this exists to remove. The package manager converts the resulting time into ticks.
    event_loop.set_control_flow(ControlFlow::Poll);
    let Loaded {
        scene,
        quads,
        carried,
        plan,
        fps,
        programs,
        router,
        score,
    } = loaded;
    let mut app = App {
        scene,
        quads,
        state: None,
        router,
        carried,
        plan,
        stream: TickStream::at_rate(f64::from(fps)),
        script: crate::script::Driver::with_programs(programs),
        score,
        shown: usize::MAX,
        frame: 1,
        last_frame_tick: None,
        held: None,
        last: std::time::Instant::now(),
        draws: 0,
        on_drop,
    };
    event_loop.run_app(&mut app)?;
    Ok(())
}
