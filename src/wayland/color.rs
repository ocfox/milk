use crate::model::color::{ColorDesc, ColorSource, Primaries, TransferFunction};
use wayland_client::{WEnum, protocol::wl_output::WlOutput};
use wayland_protocols::wp::color_management::v1::client::wp_color_management_output_v1::{
    self, WpColorManagementOutputV1,
};
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    self, WpColorManagerV1,
};
use wayland_protocols::wp::color_management::v1::client::wp_image_description_info_v1::{
    self, WpImageDescriptionInfoV1,
};
use wayland_protocols::wp::color_management::v1::client::wp_image_description_v1::{
    self, WpImageDescriptionV1,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

#[derive(Default)]
pub struct ColorQueryState {
    pub desc: ColorDesc,
    pub info_done: bool,
    pub failed: bool,
    pub info: Option<WpImageDescriptionInfoV1>,
}

impl Dispatch<WpColorManagerV1, ()> for ColorQueryState {
    fn event(
        _: &mut Self,
        _: &WpColorManagerV1,
        _: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpColorManagementOutputV1, ()> for ColorQueryState {
    fn event(
        _: &mut Self,
        _: &WpColorManagementOutputV1,
        _: wp_color_management_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for ColorQueryState {
    fn event(
        state: &mut Self,
        image_desc: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_v1::Event::Ready { .. }
            | wp_image_description_v1::Event::Ready2 { .. } => {
                state.info = Some(image_desc.get_information(qh, ()));
                image_desc.destroy();
            }
            wp_image_description_v1::Event::Failed { .. } => {
                state.failed = true;
                image_desc.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for ColorQueryState {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_info_v1::Event::TfNamed { tf } => {
                use wp_color_manager_v1::TransferFunction as WpTf;
                state.desc.transfer = match tf {
                    WEnum::Value(WpTf::Bt1886) => TransferFunction::Bt1886,
                    WEnum::Value(WpTf::Gamma22) => TransferFunction::Gamma22,
                    WEnum::Value(WpTf::ExtLinear) => TransferFunction::ExtLinear,
                    WEnum::Value(WpTf::Srgb) => TransferFunction::Srgb,
                    WEnum::Value(WpTf::St2084Pq) => TransferFunction::St2084Pq,
                    WEnum::Value(WpTf::Hlg) => TransferFunction::Hlg,
                    WEnum::Value(other) => TransferFunction::Unknown(other as u32),
                    WEnum::Unknown(u) => TransferFunction::Unknown(u),
                };
                state.desc.source = ColorSource::WaylandColorManager;
            }
            wp_image_description_info_v1::Event::PrimariesNamed { primaries } => {
                use wp_color_manager_v1::Primaries as WpPrim;
                state.desc.primaries = match primaries {
                    WEnum::Value(WpPrim::Srgb) => Primaries::Srgb,
                    WEnum::Value(WpPrim::Bt2020) => Primaries::Bt2020,
                    WEnum::Value(WpPrim::DisplayP3) => Primaries::DisplayP3,
                    WEnum::Value(other) => Primaries::Unknown(other as u32),
                    WEnum::Unknown(u) => Primaries::Unknown(u),
                };
                state.desc.source = ColorSource::WaylandColorManager;
            }
            wp_image_description_info_v1::Event::Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                // min_lum is in units of 0.0001 cd/m² per protocol spec.
                state.desc.min_lum = min_lum as f64 / 10000.0;
                state.desc.max_lum = max_lum as f64;
                state.desc.reference_lum = reference_lum as f64;
                state.desc.source = ColorSource::WaylandColorManager;
            }
            wp_image_description_info_v1::Event::Done => {
                state.info_done = true;
            }
            _ => {}
        }
    }
}

/// Queries the compositor's active color description for `output`.
pub fn query_output_color(
    conn: &Connection,
    color_mgr_name: u32,
    color_mgr_ver: u32,
    output: &WlOutput,
) -> ColorDesc {
    let mut queue: EventQueue<ColorQueryState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = ColorQueryState::default();

    let registry = conn.display().get_registry(&qh, ());
    let color_mgr =
        registry.bind::<WpColorManagerV1, _, _>(color_mgr_name, color_mgr_ver.min(2), &qh, ());
    let cm_output = color_mgr.get_output(output, &qh, ());
    let img_desc = cm_output.get_image_description(&qh, ());

    while !state.info_done && !state.failed {
        if queue.blocking_dispatch(&mut state).is_err() {
            break;
        }
    }

    let _ = state.info.take();
    let _ = img_desc;
    cm_output.destroy();
    color_mgr.destroy();

    state.desc
}

impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for ColorQueryState {
    fn event(
        _: &mut Self,
        _: &wayland_client::protocol::wl_registry::WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
