//! The current mode of each display, asked of the Wayland compositor anew each time: a resolution is changed outside
//! the app. Empty on X11 or when the compositor cannot be reached.

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};

struct Outputs(Vec<Option<(u32, u32)>>);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Outputs {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_output::WlOutput, usize> for Outputs {
    fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, .. } = event {
            if flags.contains(wl_output::Mode::Current) && width > 0 && height > 0 {
                state.0[*i] = Some((width as u32, height as u32));
            }
        }
    }
}

pub fn modes() -> Vec<(u32, u32)> {
    query().unwrap_or_default()
}

fn query() -> Option<Vec<(u32, u32)>> {
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<Outputs>(&conn).ok()?;
    let handle = queue.handle();
    let mut state = Outputs(Vec::new());
    for global in globals.contents().clone_list() {
        if global.interface == "wl_output" {
            let i = state.0.len();
            state.0.push(None);
            globals.registry().bind::<wl_output::WlOutput, _, _>(global.name, global.version.min(2), &handle, i);
        }
    }
    queue.roundtrip(&mut state).ok()?;
    Some(state.0.into_iter().flatten().collect())
}
