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
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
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
    pub output_scale: i32,
}

const DEFAULT_DPI_PPM: f64 = 96.0 / 0.0254; // 96 DPI (CSS reference pixel) in pixels per meter

/// Computes square-pixel density matching modern PNG 3.0 / HiDPI conventions (`scale * 96 DPI`).
///
/// Uses `transform.is_swapped()` directly rather than guessing from aspect ratio, and emits
/// square pixels (`px_x == px_y`) to avoid non-square EDID millimeter rounding artifacts.
fn compute_ppm(out: &OutputInfo, buf_w: u32, buf_h: u32, transform: BufferTransform) -> Option<(u32, u32)> {
    let (upright_w, _upright_h) = transform.upright_size(buf_w, buf_h);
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

struct PendingCapture {
    out: Option<OutputInfo>,
    color: ColorDesc,
    source: Option<ExtImageCaptureSourceV1>,
    session: Option<ExtImageCopyCaptureSessionV1>,
    frame: Option<ExtImageCopyCaptureFrameV1>,
    shm_buf: Option<ShmBuffer>,
    pixel_format: Option<PixelFormat>,
    stride: u32,
    buf_width: u32,
    buf_height: u32,
    shm_formats: Vec<u32>,
    constraints_done: bool,
    session_stopped: bool,
    frame_ready: bool,
    frame_failed: bool,
    transform: BufferTransform,
}

impl PendingCapture {
    fn new(out: Option<OutputInfo>, color: ColorDesc) -> Self {
        Self {
            out,
            color,
            source: None,
            session: None,
            frame: None,
            shm_buf: None,
            pixel_format: None,
            stride: 0,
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
}

struct ToplevelEntry {
    handle: ExtForeignToplevelHandleV1,
    identifier: Option<String>,
}

struct State {
    outputs: Vec<OutputInfo>,
    xdg_outputs: Vec<(usize, ZxdgOutputV1)>,
    toplevels: Vec<ToplevelEntry>,
    shm: Option<WlShm>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    capture_mgr: Option<ExtImageCopyCaptureManagerV1>,
    output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    toplevel_list: Option<ExtForeignToplevelListV1>,
    color_mgr_global: Option<(u32, u32)>,
    captures: Vec<PendingCapture>,
}

impl State {
    fn new() -> Self {
        Self {
            outputs: Vec::new(),
            xdg_outputs: Vec::new(),
            toplevels: Vec::new(),
            shm: None,
            xdg_output_mgr: None,
            capture_mgr: None,
            output_source_mgr: None,
            toplevel_source_mgr: None,
            toplevel_list: None,
            color_mgr_global: None,
            captures: Vec::new(),
        }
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
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.toplevel_source_mgr = Some(
                        registry.bind::<ExtForeignToplevelImageCaptureSourceManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "ext_foreign_toplevel_list_v1" => {
                    state.toplevel_list =
                        Some(registry.bind::<ExtForeignToplevelListV1, _, _>(name, 1, qh, ()));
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
                wl_output::Event::Geometry { x, y, .. } => {
                    if entry.logical_w == 0 {
                        entry.x = x;
                        entry.y = y;
                    }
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
                        entry.mode_w = width.max(0) as u32;
                        entry.mode_h = height.max(0) as u32;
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
                // Per xdg-output-unstable-v1, prefer wl_output.name when available.
                if entry.name.is_none() {
                    entry.name = Some(name);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.push(ToplevelEntry {
                handle: toplevel,
                identifier: None,
            });
        }
    }

    wayland_client::event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } = event
            && let Some(entry) = state.toplevels.iter_mut().find(|t| &t.handle == handle)
        {
            entry.identifier = Some(identifier);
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

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::Event,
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

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(cap) = state.captures.get_mut(*idx) else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                cap.buf_width = width;
                cap.buf_height = height;
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                let raw = match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(u) => u,
                };
                cap.shm_formats.push(raw);
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                cap.constraints_done = true;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                cap.session_stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(cap) = state.captures.get_mut(*idx) else {
            return;
        };
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                cap.transform = match transform {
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
                cap.frame_ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                let _ = reason;
                cap.frame_failed = true;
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

fn run_capture_batch(
    queue: &mut EventQueue<State>,
    state: &mut State,
    shm: &WlShm,
    prefer_10bit: bool,
) -> Result<Vec<CapturedOutput>, MilkError> {
    let qh = queue.handle();

    // 1. Wait for buffer constraints on all sessions in parallel.
    while state
        .captures
        .iter()
        .any(|c| !c.constraints_done && !c.session_stopped)
    {
        queue
            .blocking_dispatch(state)
            .map_err(|e| MilkError::CaptureFailed(e.to_string()))?;
    }

    // 2. Allocate SHM buffers and submit all frames together before dispatching.
    let mut err: Option<MilkError> = None;
    for idx in 0..state.captures.len() {
        if state.captures[idx].session_stopped {
            err = Some(MilkError::CaptureFailed(
                "capture session stopped before buffer constraints".to_string(),
            ));
            break;
        }
        let want_10bit = prefer_10bit || state.captures[idx].color.is_hdr();
        let (raw_fmt, pixel_format) =
            match pick_best_format(&state.captures[idx].shm_formats, want_10bit) {
                Ok(v) => v,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
        let shm_format = match WlShmFormat::try_from(raw_fmt) {
            Ok(f) => f,
            Err(_) => {
                err = Some(MilkError::UnsupportedFormat(raw_fmt));
                break;
            }
        };
        let width = state.captures[idx].buf_width;
        let height = state.captures[idx].buf_height;
        let Some(stride) = pixel_format.aligned_stride(width) else {
            err = Some(MilkError::CaptureFailed("stride overflow".to_string()));
            break;
        };
        let shm_buf = match ShmBuffer::new(
            shm,
            width as i32,
            height as i32,
            stride as i32,
            shm_format,
            &qh,
        ) {
            Ok(b) => b,
            Err(e) => {
                err = Some(e);
                break;
            }
        };
        let session = state.captures[idx].session.as_ref().unwrap().clone();
        let frame = session.create_frame(&qh, idx);
        frame.attach_buffer(shm_buf.wl_buffer());
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        state.captures[idx].pixel_format = Some(pixel_format);
        state.captures[idx].stride = stride;
        state.captures[idx].shm_buf = Some(shm_buf);
        state.captures[idx].frame = Some(frame);
    }

    if let Some(e) = err {
        for mut cap in state.captures.drain(..) {
            if let Some(f) = cap.frame.take() {
                f.destroy();
            }
            if let Some(s) = cap.session.take() {
                s.destroy();
            }
            if let Some(src) = cap.source.take() {
                src.destroy();
            }
        }
        return Err(e);
    }

    // 3. Wait for all submitted frames to complete concurrently.
    while state
        .captures
        .iter()
        .any(|c| !c.frame_ready && !c.frame_failed && !c.session_stopped)
    {
        queue
            .blocking_dispatch(state)
            .map_err(|e| MilkError::CaptureFailed(e.to_string()))?;
    }

    let mut results = Vec::with_capacity(state.captures.len());
    let mut failed = false;
    for mut cap in state.captures.drain(..) {
        if let Some(f) = cap.frame.take() {
            f.destroy();
        }
        if let Some(s) = cap.session.take() {
            s.destroy();
        }
        if let Some(src) = cap.source.take() {
            src.destroy();
        }
        if cap.frame_failed || cap.session_stopped {
            failed = true;
            continue;
        }
        let shm_buf = cap.shm_buf.take().unwrap();
        let pixel_format = cap.pixel_format.unwrap();
        let (upright_w, upright_h) = cap.transform.upright_size(cap.buf_width, cap.buf_height);
        let (logical_rect, ppm) = if let Some(ref out) = cap.out {
            (
                out.logical_rect(),
                compute_ppm(out, cap.buf_width, cap.buf_height, cap.transform),
            )
        } else {
            (
                Geometry {
                    x: 0,
                    y: 0,
                    width: upright_w,
                    height: upright_h,
                },
                None,
            )
        };
        results.push(CapturedOutput {
            logical_rect,
            width: cap.buf_width,
            height: cap.buf_height,
            stride: cap.stride,
            format: pixel_format,
            transform: cap.transform,
            color: cap.color,
            ppm,
            shm: shm_buf,
        });
    }

    if failed {
        return Err(MilkError::CaptureFailed(
            "compositor reported ext-image-copy-capture frame failure".to_string(),
        ));
    }

    Ok(results)
}

/// Captures one or more outputs concurrently using Sway 1.12+'s `ext-image-copy-capture-v1`.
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

    for (idx, out) in targets.into_iter().enumerate() {
        let color: ColorDesc = if let Some((cm_name, cm_ver)) = state.color_mgr_global {
            query_output_color(&conn, cm_name, cm_ver, &out.wl_output)
        } else {
            ColorDesc::default()
        };
        let source = source_mgr.create_source(&out.wl_output, &qh, ());
        let session = capture_mgr.create_session(&source, options, &qh, idx);
        let mut pending = PendingCapture::new(Some(out), color);
        pending.source = Some(source);
        pending.session = Some(session);
        state.captures.push(pending);
    }

    let captured = run_capture_batch(&mut queue, &mut state, &shm, prefer_10bit);

    for (_, xo) in state.xdg_outputs.drain(..) {
        xo.destroy();
    }
    let _ = queue.roundtrip(&mut state);

    captured
}

/// Captures a single foreign toplevel window via `ext-foreign-toplevel-image-capture-source-v1`.
pub fn capture_toplevel(
    identifier: &str,
    cursor: bool,
    prefer_10bit: bool,
) -> Result<CapturedOutput, MilkError> {
    let conn = Connection::connect_to_env().map_err(|e| MilkError::WaylandConnect(e.to_string()))?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = State::new();

    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::WaylandConnect(e.to_string()))?;
    // Second roundtrip delivers `identifier` events for all listed toplevel handles.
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
    let toplevel_source_mgr = state.toplevel_source_mgr.clone().ok_or(MilkError::MissingGlobal(
        "ext_foreign_toplevel_image_capture_source_manager_v1",
    ))?;
    let _list = state
        .toplevel_list
        .clone()
        .ok_or(MilkError::MissingGlobal("ext_foreign_toplevel_list_v1"))?;

    let Some(entry) = state
        .toplevels
        .iter()
        .find(|t| t.identifier.as_deref() == Some(identifier))
    else {
        return Err(MilkError::CaptureFailed(format!(
            "foreign toplevel not found: {identifier}"
        )));
    };

    let options = if cursor {
        ext_image_copy_capture_manager_v1::Options::PaintCursors
    } else {
        ext_image_copy_capture_manager_v1::Options::empty()
    };

    let source = toplevel_source_mgr.create_source(&entry.handle, &qh, ());
    let session = capture_mgr.create_session(&source, options, &qh, 0);
    let mut pending = PendingCapture::new(None, ColorDesc::default());
    pending.source = Some(source);
    pending.session = Some(session);
    state.captures.push(pending);

    let mut captured = run_capture_batch(&mut queue, &mut state, &shm, prefer_10bit)?;

    for t in state.toplevels.drain(..) {
        t.handle.destroy();
    }
    if let Some(list) = state.toplevel_list.take() {
        list.stop();
        list.destroy();
    }
    let _ = queue.roundtrip(&mut state);

    captured
        .pop()
        .ok_or_else(|| MilkError::CaptureFailed("empty toplevel capture result".to_string()))
}
