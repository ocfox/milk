use crate::error::MilkError;
use std::io::Write;
use std::os::fd::OwnedFd;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self, ExtDataControlDeviceV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::{
    self, ExtDataControlManagerV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{
    self, ExtDataControlOfferV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self, ExtDataControlSourceV1,
};

struct ClipboardState {
    manager: Option<ExtDataControlManagerV1>,
    seat: Option<WlSeat>,
    payload: Vec<u8>,
    mime: String,
    cancelled: bool,
}

impl Dispatch<WlRegistry, ()> for ClipboardState {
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
                "ext_data_control_manager_v1" => {
                    state.manager = Some(registry.bind::<ExtDataControlManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for ClipboardState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for ClipboardState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: ext_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for ClipboardState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                // We only advertise our own selection and never read incoming offers.
                id.destroy();
            }
            ext_data_control_device_v1::Event::Finished => {
                state.cancelled = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(ClipboardState, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for ClipboardState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlOfferV1,
        _: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for ClipboardState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                if mime_type == state.mime {
                    let owned: OwnedFd = fd;
                    let mut file = std::fs::File::from(owned);
                    let _ = file.write_all(&state.payload);
                }
            }
            ext_data_control_source_v1::Event::Cancelled => {
                state.cancelled = true;
            }
            _ => {}
        }
    }
}

/// Serves `payload` on the Wayland clipboard via `ext-data-control-v1`
/// until another selection replaces it.
pub fn copy_to_clipboard(payload: Vec<u8>, mime: &str) -> Result<(), MilkError> {
    let conn = Connection::connect_to_env().map_err(|e| MilkError::Clipboard(e.to_string()))?;
    let mut queue: EventQueue<ClipboardState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = ClipboardState {
        manager: None,
        seat: None,
        payload,
        mime: mime.to_string(),
        cancelled: false,
    };

    let _registry = conn.display().get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| MilkError::Clipboard(e.to_string()))?;

    let manager = state
        .manager
        .clone()
        .ok_or(MilkError::MissingGlobal("ext_data_control_manager_v1"))?;
    let seat = state
        .seat
        .clone()
        .ok_or(MilkError::MissingGlobal("wl_seat"))?;

    let device = manager.get_data_device(&seat, &qh, ());
    let source = manager.create_data_source(&qh, ());
    source.offer(state.mime.clone());
    device.set_selection(Some(&source));

    while !state.cancelled {
        queue
            .blocking_dispatch(&mut state)
            .map_err(|e| MilkError::Clipboard(e.to_string()))?;
    }

    source.destroy();
    device.destroy();
    manager.destroy();
    Ok(())
}
