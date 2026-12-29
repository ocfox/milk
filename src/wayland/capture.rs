use crate::error::MilkError;
use crate::model::color::ColorDesc;
use crate::model::frame::{BufferTransform, CapturedOutput};
use crate::model::pixel::{Geometry, PixelFormat};
use crate::wayland::color::query_output_color;
use crate::wayland::shm::ShmBuffer;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::{self, Transform, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{Format as WlShmFormat, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    self, ExtImageCopyCaptureFrameV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{
    self, ExtImageCopyCaptureManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{
    self, ExtImageCopyCaptureSessionV1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};

#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub wl_output: WlOutput,
    pub name: Option<String>,
    pub x: i32,
    pub y: i32,
    pub logical_w: u32,
    pub logical_h: u32,
    pub mode_w: u32,
    pub mode_h: u32,
    pub phys_w_mm: i32,
    pub phys_h_mm: i32,
    pub output_scale: i32,
}

const DEFAULT_DPI_PPM: f64 = 96.0 / 0.0254; // 96 DPI in pixels per meter

fn compute_ppm(
    out: &OutputInfo,
    upright_w: u32,
    upright_h: u32,
) -> Option<(u32, u32)> {
    if out.phys_w_mm > 0 && out.phys_h_mm > 0 {
        // wl_output::Geometry reports physical size in unrotated panel orientation.
        let panel_swapped = out.mode_w > 0
            && out.mode_h > 0
            && (out.mode_w > out.mode_h) != (upright_w > upright_h)
            && out.mode_w != out.mode_h;
        let (pw_mm, ph_mm) = if panel_swapped {
            (out.phys_h_mm, out.phys_w_mm)
        } else {
            (out.phys_w_mm, out.phys_h_mm)
        };
        let px_x = (upright_w as f64 / (pw_mm as f64 / 1000.0)).round();
        let px_y = (upright_h as f64 / (ph_mm as f64 / 1000.0)).round();
        if px_x >= 1.0 && px_y >= 1.0 && px_x <= u32::MAX as f64 && px_y <= u32::MAX as f64 {
            return Some((px_x as u32, px_y as u32));
        }
    }
    let scale = if out.logical_w > 0 {
        (upright_w as f64 / out.logical_w as f64).max(1.0)
    } else {
        out.output_scale.max(1) as f64
    };
    let ppm = (scale * DEFAULT_DPI_PPM).round() as u32;
    Some((ppm, ppm))
}

impl OutputInfo {
    pub fn logical_rect(&self) -> Geometry {
        Geometry {
            x: self.x,
            y: self.y,
            width: if self.logical_w > 0 {
                self.logical_w
            } else {
                self.mode_w
            },
            height: if self.logical_h > 0 {
                self.logical_h
            } else {
                self.mode_h
            },
        }
    }
}

struct State {
    outputs: Vec<OutputInfo>,
    xdg_outputs: Vec<(usize, ZxdgOutputV1)>,
    shm: Option<WlShm>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    capture_mgr: Option<ExtImageCopyCaptureManagerV1>,
    output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    color_mgr_global: Option<(u32, u32)>,

    // Active ext_image_copy_capture session state
    buf_width: u32,
    buf_height: u32,
    shm_formats: Vec<u32>,
    constraints_done: bool,
    session_stopped: bool,
    frame_ready: bool,
    frame_failed: bool,
    transform: BufferTransform,
}

impl State {
    fn new() -> Self {
        Self {
            outputs: Vec::new(),
            xdg_outputs: Vec::new(),
            shm: None,
            xdg_output_mgr: None,
            capture_mgr: None,
            output_source_mgr: None,
            color_mgr_global: None,
            buf_width: 0,
            buf_height: 0,
            shm_formats: Vec::new(),
            constraints_done: false,
            session_stopped: false,
            frame_ready: false,
            frame_failed: false,
            transform: BufferTransform::Normal,
        }
    }

    fn reset_capture(&mut self) {
        self.buf_width = 0;
        self.buf_height = 0;
        self.shm_formats.clear();
        self.constraints_done = false;
        self.session_stopped = false;
        self.frame_ready = false;
        self.frame_failed = false;
        self.transform = BufferTransform::Normal;
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(OutputInfo {
                        wl_output,
                        name: None,
                        x: 0,
                        y: 0,
                        logical_w: 0,
                        logical_h: 0,
                        mode_w: 0,
                        mode_h: 0,
                        phys_w_mm: 0,
                        phys_h_mm: 0,
                        output_scale: 1,
                    });
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, 1, qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    state.xdg_output_mgr = Some(registry.bind::<ZxdgOutputManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.capture_mgr = Some(registry.bind::<ExtImageCopyCaptureManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.output_source_mgr =
                        Some(registry.bind::<ExtOutputImageCaptureSourceManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                }
                "wp_color_manager_v1" => {
                    state.color_mgr_global = Some((name, version));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(entry) = state.outputs.iter_mut().find(|o| &o.wl_output == output) {
            match event {
                wl_output::Event::Name { name } => entry.name = Some(name),
                wl_output::Event::Geometry {
                    x,
                    y,
                    physical_width,
                    physical_height,
                    ..
                } => {
                    if entry.logical_w == 0 {
                        entry.x = x;
                        entry.y = y;
                    }
                    entry.phys_w_mm = physical_width;
                    entry.phys_h_mm = physical_height;
                }
                wl_output::Event::Scale { factor } => {
                    entry.output_scale = factor.max(1);
                }
                wl_output::Event::Mode {
                    flags,
                    width,
                    height,
                    ..
                } => {
                    let is_current = match flags {
                        WEnum::Value(f) => f.contains(wl_output::Mode::Current),
                        WEnum::Unknown(u) => (u & 1) != 0,
                    };
                    if is_current {
                        entry.mode_w = width as u32;
                        entry.mode_h = height as u32;
                    }
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.x = x;
                entry.y = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_w = width.max(0) as u32;
                entry.logical_h = height.max(0) as u32;
            }
            zxdg_output_v1::Event::Name { name } => {
                entry.name = Some(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlShm, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wayland_client::protocol::wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureManagerV1,
        _: ext_image_copy_capture_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtOutputImageCaptureSourceManagerV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCaptureSourceV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtImageCaptureSourceV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.buf_width = width;
                state.buf_height = height;
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                let raw = match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(u) => u,
                };
                state.shm_formats.push(raw);
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                state.constraints_done = true;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.session_stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                state.transform = match transform {
                    WEnum::Value(Transform::Normal) => BufferTransform::Normal,
                    WEnum::Value(Transform::_90) => BufferTransform::Rot90,
                    WEnum::Value(Transform::_180) => BufferTransform::Rot180,
                    WEnum::Value(Transform::_270) => BufferTransform::Rot270,
                    WEnum::Value(Transform::Flipped) => BufferTransform::Flipped,
                    WEnum::Value(Transform::Flipped90) => BufferTransform::Flipped90,
                    WEnum::Value(Transform::Flipped180) => BufferTransform::Flipped180,
                    WEnum::Value(Transform::Flipped270) => BufferTransform::Flipped270,
                    _ => BufferTransform::Normal,
                };
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                state.frame_ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                let _ = reason;
                state.frame_failed = true;
            }
            _ => {}
        }
    }
}

fn pick_best_format(formats: &[u32], prefer_10bit: bool) -> Result<(u32, PixelFormat), MilkError> {
    formats
        .iter()
        .copied()
        .filter_map(|raw| {
            let pf = PixelFormat::from_fourcc(raw);
            pf.priority(prefer_10bit).map(|score| (score, raw, pf))
        })
        .min_by_key(|(score, _, _)| *score)
        .map(|(_, raw, pf)| (raw, pf))
        .ok_or_else(|| {
            let first = formats.first().copied().unwrap_or(0);
            MilkError::UnsupportedFormat(first)
        })
}

/// Captures one or more outputs using Sway 1.12+'s `ext-image-copy-capture-v1` protocol.
pub fn capture_outputs(
    target_name: Option<&str>,
    geometry: Option<Geometry>,
    cursor: bool,
    prefer_10bit: bool,
) -> Result<Vec<CapturedOutput>, MilkError> {
    let conn = Connection::connect_to_env().map_err(|e| MilkError::WaylandConnect(e.to_string()))?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = State::new();

    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::WaylandConnect(e.to_string()))?;

    // Bind xdg_output for accurate logical positions/sizes under fractional/integer scaling.
    if let Some(ref mgr) = state.xdg_output_mgr {
        for (idx, out) in state.outputs.iter().enumerate() {
            let xo = mgr.get_xdg_output(&out.wl_output, &qh, idx);
            state.xdg_outputs.push((idx, xo));
        }
    }
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::WaylandConnect(e.to_string()))?;

    let shm = state
        .shm
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_shm"))?;
    let capture_mgr = state
        .capture_mgr
        .clone()
        .ok_or(MilkError::MissingGlobal("ext_image_copy_capture_manager_v1"))?;
    let source_mgr = state.output_source_mgr.clone().ok_or(MilkError::MissingGlobal(
        "ext_output_image_capture_source_manager_v1",
    ))?;

    let targets: Vec<OutputInfo> = if let Some(name) = target_name {
        let found = state
            .outputs
            .iter()
            .find(|o| o.name.as_deref() == Some(name))
            .cloned()
            .ok_or_else(|| MilkError::OutputNotFound(name.to_string()))?;
        vec![found]
    } else if let Some(geom) = geometry {
        let hits: Vec<OutputInfo> = state
            .outputs
            .iter()
            .filter(|o| o.logical_rect().intersect(geom).is_some())
            .cloned()
            .collect();
        if hits.is_empty() {
            return Err(MilkError::InvalidGeometry(
                "requested geometry does not intersect any output".to_string(),
            ));
        }
        hits
    } else {
        if state.outputs.is_empty() {
            return Err(MilkError::CaptureFailed("no Wayland outputs found".to_string()));
        }
        state.outputs.clone()
    };

    let options = if cursor {
        ext_image_copy_capture_manager_v1::Options::PaintCursors
    } else {
        ext_image_copy_capture_manager_v1::Options::empty()
    };

    let mut captured = Vec::with_capacity(targets.len());

    for out in targets {
        let color: ColorDesc = if let Some((cm_name, cm_ver)) = state.color_mgr_global {
            query_output_color(&conn, cm_name, cm_ver, &out.wl_output)
        } else {
            ColorDesc::default()
        };

        state.reset_capture();
        let source = source_mgr.create_source(&out.wl_output, &qh, ());
        let session = capture_mgr.create_session(&source, options, &qh, ());

        while !state.constraints_done && !state.session_stopped {
            queue
                .blocking_dispatch(&mut state)
                .map_err(|e| MilkError::CaptureFailed(e.to_string()))?;
        }
        if state.session_stopped {
            session.destroy();
            source.destroy();
            return Err(MilkError::CaptureFailed(
                "capture session stopped before buffer constraints".to_string(),
            ));
        }

        let want_10bit = prefer_10bit || color.is_hdr();
        let (raw_fmt, pixel_format) = pick_best_format(&state.shm_formats, want_10bit)?;
        let shm_format = WlShmFormat::try_from(raw_fmt)
            .map_err(|_| MilkError::UnsupportedFormat(raw_fmt))?;

        let width = state.buf_width;
        let height = state.buf_height;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| MilkError::CaptureFailed("stride overflow".to_string()))?;

        let shm_buf = ShmBuffer::new(
            &shm,
            width as i32,
            height as i32,
            stride as i32,
            shm_format,
            &qh,
        )?;

        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(shm_buf.wl_buffer());
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();

        while !state.frame_ready && !state.frame_failed && !state.session_stopped {
            queue
                .blocking_dispatch(&mut state)
                .map_err(|e| MilkError::CaptureFailed(e.to_string()))?;
        }

        let transform = state.transform;
        let failed = state.frame_failed || state.session_stopped;
        frame.destroy();
        session.destroy();
        source.destroy();

        if failed {
            return Err(MilkError::CaptureFailed(
                "compositor reported ext-image-copy-capture frame failure".to_string(),
            ));
        }

        let (upright_w, upright_h) = transform.upright_size(width, height);
        let ppm = compute_ppm(&out, upright_w, upright_h);

        captured.push(CapturedOutput {
            logical_rect: out.logical_rect(),
            width,
            height,
            stride,
            format: pixel_format,
            transform,
            color,
            ppm,
            shm: shm_buf,
        });
    }

    for (_, xo) in state.xdg_outputs.drain(..) {
        xo.destroy();
    }

    Ok(captured)
}
