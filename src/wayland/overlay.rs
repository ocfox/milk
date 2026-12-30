use crate::cli::ToneMapAlgo;
use crate::error::MilkError;
use crate::model::frame::{BufferTransform, CapturedOutput, Channels};
use crate::model::pixel::{Geometry, PixelFormat};
use crate::transform::{SampleRect, simd, tonemap};
use crate::wayland::shm::ShmBuffer;
use rayon::prelude::*;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::{Format as WlShmFormat, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape as CursorShape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

const KEY_ESC: u32 = 1;
const BTN_LEFT: u32 = 0x110;
const BORDER_PX: i32 = 2;
const MIN_SELECTION_PX: i32 = 4;

enum PreviewBuffer {
    /// Zero-copy alias to the captured `memfd` when already `Xrgb8888` and right-side-up.
    Reused { pool: WlShmPool, buffer: WlBuffer },
    /// Single allocated preview SHM buffer written directly in parallel (zero extra Vec copy).
    Converted(ShmBuffer),
}

impl PreviewBuffer {
    fn wl_buffer(&self) -> &WlBuffer {
        match self {
            Self::Reused { buffer, .. } => buffer,
            Self::Converted(shm) => shm.wl_buffer(),
        }
    }

    fn destroy(self) {
        if let Self::Reused { pool, buffer } = self {
            buffer.destroy();
            pool.destroy();
        }
    }
}

struct OverlayLayer {
    surface: WlSurface,
    viewport: WpViewport,
    subsurface: WlSubsurface,
    buffer: WlBuffer,
}

impl OverlayLayer {
    fn set_rect(&self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
            return;
        }
        self.subsurface.set_position(x, y);
        self.surface.attach(Some(&self.buffer), 0, 0);
        self.viewport.set_destination(w, h);
        self.surface.commit();
    }

    fn destroy(self) {
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

struct OutputSurface {
    logical_rect: Geometry,
    surface: WlSurface,
    viewport: WpViewport,
    layer_surface: ZwlrLayerSurfaceV1,
    preview: PreviewBuffer,
    dim_layers: [OverlayLayer; 4],    // top, bottom, left, right
    border_layers: [OverlayLayer; 4], // top, bottom, left, right
    last_clipped: Option<Geometry>,
    configured: bool,
}

impl OutputSurface {
    /// Updates subsurface geometry only when the clipped selection actually changed.
    fn update_selection(&mut self, sel: Option<Geometry>, force: bool) -> bool {
        let clipped = sel.and_then(|s| s.intersect(self.logical_rect));
        if !force && clipped == self.last_clipped {
            return false;
        }
        self.last_clipped = clipped;

        let lw = self.logical_rect.width as i32;
        let lh = self.logical_rect.height as i32;

        let Some(c) = clipped else {
            self.dim_layers[0].set_rect(0, 0, lw, lh);
            for dim in self.dim_layers.iter().skip(1) {
                dim.set_rect(0, 0, 0, 0);
            }
            for b in &self.border_layers {
                b.set_rect(0, 0, 0, 0);
            }
            return true;
        };

        let rx = c.x - self.logical_rect.x;
        let ry = c.y - self.logical_rect.y;
        let rw = c.width as i32;
        let rh = c.height as i32;

        self.dim_layers[0].set_rect(0, 0, lw, ry);
        self.dim_layers[1].set_rect(0, ry + rh, lw, lh - (ry + rh));
        self.dim_layers[2].set_rect(0, ry, rx, rh);
        self.dim_layers[3].set_rect(rx + rw, ry, lw - (rx + rw), rh);

        let t = BORDER_PX;
        self.border_layers[0].set_rect(rx, ry, rw, t);
        self.border_layers[1].set_rect(rx, (ry + rh - t).max(ry), rw, t);
        self.border_layers[2].set_rect(rx, ry, t, rh);
        self.border_layers[3].set_rect((rx + rw - t).max(rx), ry, t, rh);

        true
    }

    fn destroy(self) {
        for layer in self.dim_layers {
            layer.destroy();
        }
        for layer in self.border_layers {
            layer.destroy();
        }
        self.preview.destroy();
        self.layer_surface.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

struct LiveOutput {
    wl_output: WlOutput,
    x: i32,
    y: i32,
    logical_w: u32,
    logical_h: u32,
}

impl LiveOutput {
    fn rect(&self) -> Geometry {
        Geometry {
            x: self.x,
            y: self.y,
            width: self.logical_w,
            height: self.logical_h,
        }
    }
}

struct OverlayState {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    seat: Option<WlSeat>,
    layer_shell: Option<ZwlrLayerShellV1>,
    viewporter: Option<WpViewporter>,
    single_pixel: Option<WpSinglePixelBufferManagerV1>,
    cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,

    outputs: Vec<LiveOutput>,
    xdg_outputs: Vec<ZxdgOutputV1>,
    surfaces: Vec<OutputSurface>,
    dim_buf: Option<WlBuffer>,
    border_buf: Option<WlBuffer>,
    empty_region: Option<WlRegion>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    cursor_shape_dev: Option<WpCursorShapeDeviceV1>,

    active_output_idx: Option<usize>,
    press_output_idx: Option<usize>,
    windows: Vec<Geometry>,
    hovered_window: Option<Geometry>,
    cursor_pos: (i32, i32),
    drag_start: Option<(i32, i32)>,
    selection: Option<Geometry>,
    frame_pending: bool,
    dirty: bool,
    done: bool,
    cancelled: bool,
}

impl OverlayState {
    fn new(windows: Vec<Geometry>) -> Self {
        Self {
            compositor: None,
            subcompositor: None,
            shm: None,
            seat: None,
            layer_shell: None,
            viewporter: None,
            single_pixel: None,
            cursor_shape_mgr: None,
            xdg_output_mgr: None,
            outputs: Vec::new(),
            xdg_outputs: Vec::new(),
            surfaces: Vec::new(),
            dim_buf: None,
            border_buf: None,
            empty_region: None,
            pointer: None,
            keyboard: None,
            cursor_shape_dev: None,
            active_output_idx: None,
            press_output_idx: None,
            windows,
            hovered_window: None,
            cursor_pos: (0, 0),
            drag_start: None,
            selection: None,
            frame_pending: false,
            dirty: false,
            done: false,
            cancelled: false,
        }
    }

    fn find_window_at(&self, x: i32, y: i32) -> Option<Geometry> {
        self.windows
            .iter()
            .copied()
            .find(|w| x >= w.x && x < w.right() && y >= w.y && y < w.bottom())
    }

    fn active_highlight(&self) -> Option<Geometry> {
        if self.drag_start.is_some() {
            self.selection
        } else {
            self.hovered_window
        }
    }

    fn flush_selection(&mut self, qh: &QueueHandle<Self>) {
        let sel = self.active_highlight();
        let mut arm_surface: Option<WlSurface> = None;
        for s in &mut self.surfaces {
            if s.configured && s.update_selection(sel, false) {
                if arm_surface.is_none() {
                    arm_surface = Some(s.surface.clone());
                } else {
                    s.surface.commit();
                }
            }
        }
        if let Some(surf) = arm_surface {
            let _cb = surf.frame(qh, ());
            self.frame_pending = true;
            surf.commit();
        }
        self.dirty = false;
    }

    fn update_hover(&mut self, qh: &QueueHandle<Self>) {
        let (cx, cy) = self.cursor_pos;
        let next = self.find_window_at(cx, cy);
        if next == self.hovered_window {
            return;
        }
        self.hovered_window = next;
        if self.frame_pending {
            self.dirty = true;
        } else {
            self.flush_selection(qh);
        }
    }

    fn update_drag(&mut self, qh: &QueueHandle<Self>) {
        let Some((sx, sy)) = self.drag_start else {
            return;
        };
        let (cx, cy) = self.cursor_pos;
        let x0 = sx.min(cx);
        let y0 = sy.min(cy);
        let x1 = sx.max(cx);
        let y1 = sy.max(cy);
        self.selection = if x1 - x0 >= 1 && y1 - y0 >= 1 {
            Some(Geometry {
                x: x0,
                y: y0,
                width: (x1 - x0) as u32,
                height: (y1 - y0) as u32,
            })
        } else {
            None
        };

        if self.frame_pending {
            self.dirty = true;
        } else {
            self.flush_selection(qh);
        }
    }
}

/// Converts `cap` directly into a newly allocated `Xrgb8888` SHM buffer in a single parallel pass
/// (or aliases the captured `memfd` directly with zero copy when already `Xrgb8888`).
fn build_preview_buffer(
    shm: &WlShm,
    cap: &CapturedOutput,
    algo: ToneMapAlgo,
    qh: &QueueHandle<OverlayState>,
) -> Result<PreviewBuffer, MilkError> {
    // Fast path: zero copy, zero allocation, zero CPU loops.
    if cap.format == PixelFormat::Xrgb8888
        && cap.transform == BufferTransform::Normal
        && !cap.color.is_hdr()
    {
        let pool = shm.create_pool(cap.shm.fd(), cap.shm.size() as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            cap.width as i32,
            cap.height as i32,
            cap.stride as i32,
            WlShmFormat::Xrgb8888,
            qh,
            (),
        );
        return Ok(PreviewBuffer::Reused { pool, buffer });
    }

    // Conversion path: write directly into the mmap'd SHM buffer in upright orientation.
    let (uw, uh) = cap.upright_size();
    let mut frame_buf = ShmBuffer::new(
        shm,
        uw as i32,
        uh as i32,
        (uw * 4) as i32,
        WlShmFormat::Xrgb8888,
        qh,
    )?;
    let raw = cap.as_raw();
    let w = uw as usize;
    let h = uh as usize;
    let dst = frame_buf.as_mut_slice();
    let rect = SampleRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    if raw.color.is_hdr() {
        tonemap::tonemap_to_u8(&raw, rect, Channels::Rgba, dst, algo)?;
    } else {
        simd::swizzle_to_u8(&raw, rect, Channels::Rgba, dst)?;
    }
    let row_bytes = w * 4;
    dst[..row_bytes * h]
        .par_chunks_exact_mut(row_bytes)
        .for_each(|row| {
            let (pixels, _) = row.as_chunks_mut::<4>();
            for px in pixels {
                px.swap(0, 2);
                px[3] = 255;
            }
        });

    Ok(PreviewBuffer::Converted(frame_buf))
}

fn create_overlay_layer(
    compositor: &WlCompositor,
    subcompositor: &WlSubcompositor,
    viewporter: &WpViewporter,
    parent: &WlSurface,
    empty_region: &WlRegion,
    buf: &WlBuffer,
    qh: &QueueHandle<OverlayState>,
) -> OverlayLayer {
    let surface = compositor.create_surface(qh, ());
    surface.set_input_region(Some(empty_region));
    let viewport = viewporter.get_viewport(&surface, qh, ());
    let subsurface = subcompositor.get_subsurface(&surface, parent, qh, ());
    subsurface.set_sync();
    subsurface.place_above(parent);
    OverlayLayer {
        surface,
        viewport,
        subsurface,
        buffer: buf.clone(),
    }
}

/// Shows a freeze-frame `zwlr_layer_shell_v1` overlay across all captured outputs.
///
/// Uses a dedicated Wayland connection so layer-shell/input dispatch stays completely
/// decoupled from capture sessions. Hovering highlights visible windows from Sway IPC;
/// clicking selects that window, dragging selects a free-form region.
pub fn select_region(
    captured: &[CapturedOutput],
    windows: Vec<Geometry>,
    algo: ToneMapAlgo,
) -> Result<Option<Geometry>, MilkError> {
    if captured.is_empty() {
        return Err(MilkError::CaptureFailed(
            "no captured outputs for overlay".to_string(),
        ));
    }

    let conn = Connection::connect_to_env().map_err(|e| MilkError::WaylandConnect(e.to_string()))?;
    let mut queue: EventQueue<OverlayState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = OverlayState::new(windows);

    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::WaylandConnect(e.to_string()))?;

    let xdg_mgr = state
        .xdg_output_mgr
        .clone()
        .ok_or(MilkError::MissingGlobal("zxdg_output_manager_v1"))?;
    for (idx, out) in state.outputs.iter().enumerate() {
        let xo = xdg_mgr.get_xdg_output(&out.wl_output, &qh, idx);
        state.xdg_outputs.push(xo);
    }
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::WaylandConnect(e.to_string()))?;

    let compositor = state
        .compositor
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_compositor"))?;
    let subcompositor = state
        .subcompositor
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_subcompositor"))?;
    let shm = state
        .shm
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_shm"))?;
    let seat = state
        .seat
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_seat"))?;
    let layer_shell = state
        .layer_shell
        .clone()
        .ok_or(MilkError::MissingGlobal("zwlr_layer_shell_v1"))?;
    let viewporter = state
        .viewporter
        .clone()
        .ok_or(MilkError::MissingGlobal("wp_viewporter"))?;
    let single_pixel = state
        .single_pixel
        .clone()
        .ok_or(MilkError::MissingGlobal("wp_single_pixel_buffer_manager_v1"))?;

    let dim_a = (0.45 * u32::MAX as f64) as u32;
    let dim_buf = single_pixel.create_u32_rgba_buffer(0, 0, 0, dim_a, &qh, ());
    let border_buf =
        single_pixel.create_u32_rgba_buffer(u32::MAX / 2, u32::MAX, u32::MAX, u32::MAX, &qh, ());
    let empty_region = compositor.create_region(&qh, ());

    state.dim_buf = Some(dim_buf.clone());
    state.border_buf = Some(border_buf.clone());
    state.empty_region = Some(empty_region.clone());

    let pointer = seat.get_pointer(&qh, ());
    let keyboard = seat.get_keyboard(&qh, ());
    if let Some(ref mgr) = state.cursor_shape_mgr {
        state.cursor_shape_dev = Some(mgr.get_pointer(&pointer, &qh, ()));
    }
    state.pointer = Some(pointer);
    state.keyboard = Some(keyboard);

    let mut surfaces = Vec::new();
    for cap in captured {
        let Some(live) = state
            .outputs
            .iter()
            .find(|o| o.rect() == cap.logical_rect)
        else {
            continue;
        };

        let preview = build_preview_buffer(&shm, cap, algo, &qh)?;
        let surface = compositor.create_surface(&qh, ());
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            Some(&live.wl_output),
            Layer::Overlay,
            "milk-select".to_string(),
            &qh,
            surfaces.len(),
        );
        layer_surface.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer_surface.set_exclusive_zone(-1);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer_surface.set_size(0, 0);

        let dim_layers = [
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &dim_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &dim_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &dim_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &dim_buf,
                &qh,
            ),
        ];
        let border_layers = [
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &border_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &border_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &border_buf,
                &qh,
            ),
            create_overlay_layer(
                &compositor,
                &subcompositor,
                &viewporter,
                &surface,
                &empty_region,
                &border_buf,
                &qh,
            ),
        ];

        surface.commit();

        surfaces.push(OutputSurface {
            logical_rect: cap.logical_rect,
            surface,
            viewport,
            layer_surface,
            preview,
            dim_layers,
            border_layers,
            last_clipped: None,
            configured: false,
        });
    }

    if surfaces.is_empty() {
        return Err(MilkError::CaptureFailed(
            "no matching live outputs for overlay".to_string(),
        ));
    }
    state.surfaces = surfaces;

    while !state.done && !state.cancelled {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| MilkError::CaptureFailed(e.to_string()))?;
    }

    let result = if state.cancelled {
        None
    } else {
        state
            .selection
            .filter(|g| g.width as i32 >= MIN_SELECTION_PX && g.height as i32 >= MIN_SELECTION_PX)
            .or(state.hovered_window)
            .or_else(|| {
                state
                    .press_output_idx
                    .and_then(|i| state.surfaces.get(i).map(|s| s.logical_rect))
            })
    };

    for s in state.surfaces.drain(..) {
        s.destroy();
    }
    if let Some(d) = state.cursor_shape_dev.take() {
        d.destroy();
    }
    if let Some(p) = state.pointer.take() {
        p.release();
    }
    if let Some(k) = state.keyboard.take() {
        k.release();
    }
    if let Some(r) = state.empty_region.take() {
        r.destroy();
    }
    if let Some(b) = state.dim_buf.take() {
        b.destroy();
    }
    if let Some(b) = state.border_buf.take() {
        b.destroy();
    }
    for xo in state.xdg_outputs.drain(..) {
        xo.destroy();
    }
    let _ = queue.roundtrip(&mut state);

    Ok(result)
}

impl Dispatch<WlRegistry, ()> for OverlayState {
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
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" => {
                    state.subcompositor =
                        Some(registry.bind::<WlSubcompositor, _, _>(name, 1, qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, 1, qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    let wl_output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(LiveOutput {
                        wl_output,
                        x: 0,
                        y: 0,
                        logical_w: 0,
                        logical_h: 0,
                    });
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ()));
                }
                "wp_viewporter" => {
                    state.viewporter = Some(registry.bind::<WpViewporter, _, _>(name, 1, qh, ()));
                }
                "wp_single_pixel_buffer_manager_v1" => {
                    state.single_pixel =
                        Some(registry.bind::<WpSinglePixelBufferManagerV1, _, _>(name, 1, qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_mgr = Some(registry.bind::<WpCursorShapeManagerV1, _, _>(
                        name,
                        version.min(2),
                        qh,
                        (),
                    ));
                }
                "zxdg_output_manager_v1" => {
                    state.xdg_output_mgr = Some(registry.bind::<ZxdgOutputManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for OverlayState {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(*idx) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                out.x = x;
                out.y = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                out.logical_w = width.max(0) as u32;
                out.logical_h = height.max(0) as u32;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, usize> for OverlayState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer_surface.ack_configure(serial);
                let highlight = state.active_highlight();
                if let Some(s) = state.surfaces.get_mut(*idx) {
                    if !s.configured {
                        s.configured = true;
                        let lw = s.logical_rect.width as i32;
                        let lh = s.logical_rect.height as i32;
                        s.surface.attach(Some(s.preview.wl_buffer()), 0, 0);
                        s.viewport.set_destination(lw, lh);
                    }
                    s.update_selection(highlight, true);
                    s.surface.commit();
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for OverlayState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.frame_pending = false;
            if state.dirty {
                state.flush_selection(qh);
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for OverlayState {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                if let Some(idx) = state.surfaces.iter().position(|s| s.surface == surface) {
                    state.active_output_idx = Some(idx);
                    let r = state.surfaces[idx].logical_rect;
                    state.cursor_pos = (
                        r.x + surface_x.round() as i32,
                        r.y + surface_y.round() as i32,
                    );
                    if state.drag_start.is_none() {
                        state.update_hover(qh);
                    }
                }
                if let Some(ref dev) = state.cursor_shape_dev {
                    dev.set_shape(serial, CursorShape::Crosshair);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(idx) = state.active_output_idx {
                    let r = state.surfaces[idx].logical_rect;
                    state.cursor_pos = (
                        r.x + surface_x.round() as i32,
                        r.y + surface_y.round() as i32,
                    );
                    if state.drag_start.is_some() {
                        state.update_drag(qh);
                    } else {
                        state.update_hover(qh);
                    }
                }
            }
            wl_pointer::Event::Button {
                button,
                state: btn_state,
                ..
            } if button == BTN_LEFT => match btn_state {
                WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                    state.press_output_idx = state.active_output_idx;
                    state.drag_start = Some(state.cursor_pos);
                    state.hovered_window = state.find_window_at(state.cursor_pos.0, state.cursor_pos.1);
                    state.update_drag(qh);
                }
                WEnum::Value(wl_pointer::ButtonState::Released) if state.drag_start.is_some() => {
                    state.update_drag(qh);
                    state.done = true;
                }
                _ => {}
            },
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for OverlayState {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: wl_client_state,
            ..
        } = event
            && key == KEY_ESC
            && matches!(wl_client_state, WEnum::Value(wl_keyboard::KeyState::Pressed))
        {
            state.cancelled = true;
        }
    }
}

macro_rules! noop_dispatch {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for OverlayState {
                fn event(
                    _: &mut Self,
                    _: &$ty,
                    _: <$ty as wayland_client::Proxy>::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {}
            }
        )*
    };
}

noop_dispatch!(
    WlCompositor,
    WlSubcompositor,
    WlSubsurface,
    WlSurface,
    WlRegion,
    WlShm,
    WlShmPool,
    WlBuffer,
    WlSeat,
    WlOutput,
    ZxdgOutputManagerV1,
    ZwlrLayerShellV1,
    WpViewporter,
    WpViewport,
    WpSinglePixelBufferManagerV1,
    WpCursorShapeManagerV1,
    WpCursorShapeDeviceV1,
);
