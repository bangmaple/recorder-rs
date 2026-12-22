//! The microphones the user can choose from.

/// One capture device. `id` is what the OS knows it by (and what settings keep), `name` is what the user reads.
#[derive(Debug, Clone, PartialEq)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Every microphone that can be recorded from now. Blocking: callers use a worker thread.
#[cfg(target_os = "linux")]
pub fn list_inputs() -> Result<Vec<InputDevice>, String> {
    use super::pulse::{pactl, parse_sources};
    let sources = parse_sources(&pactl(&["--format=json", "list", "sources"])?)?;
    let default = pactl(&["get-default-source"])?;
    Ok(pulse_inputs(&sources, default.trim()))
}

/// A monitor is what an output plays, not a microphone.
#[cfg(target_os = "linux")]
fn pulse_inputs(sources: &[super::pulse::SourceInfo], default: &str) -> Vec<InputDevice> {
    sources
        .iter()
        .filter(|s| !s.is_monitor)
        .map(|s| InputDevice {
            id: s.name.clone(),
            name: if s.description.is_empty() { &s.name } else { &s.description }.clone(),
            is_default: s.name == default,
        })
        .collect()
}

/// Every microphone that can be recorded from now. Blocking: callers use a worker thread.
#[cfg(windows)]
pub fn list_inputs() -> Result<Vec<InputDevice>, String> {
    use wasapi::{initialize_mta, DeviceEnumerator, Direction};
    initialize_mta().ok().map_err(|e| format!("COM initialization failed: {e}"))?;
    let enumerator = DeviceEnumerator::new().map_err(|e| format!("audio device enumerator failed: {e}"))?;
    // no default device is what a machine with no microphone reports
    let default = enumerator.get_default_device(&Direction::Capture).and_then(|d| d.get_id()).unwrap_or_default();
    let list = |e| format!("microphone list failed: {e}");
    let devices = enumerator.get_device_collection(&Direction::Capture).map_err(list)?;
    let count = devices.get_nbr_devices().map_err(list)?;
    // a device unplugged while we read it is left out; it must not hide the others
    Ok((0..count)
        .filter_map(|i| {
            let device = devices.get_device_at_index(i).ok()?;
            let id = device.get_id().ok()?;
            let name = device.get_friendlyname().unwrap_or_else(|_| id.clone());
            Some(InputDevice { is_default: id == default, id, name })
        })
        .collect())
}

/// Every microphone that can be recorded from now. Blocking: callers use a worker thread.
#[cfg(target_os = "macos")]
pub fn list_inputs() -> Result<Vec<InputDevice>, String> {
    use crate::meeting::macos::{get, ids, string, GLOBAL, SYSTEM_OBJECT};
    const DEVICES: u32 = u32::from_be_bytes(*b"dev#");
    const DEFAULT_INPUT: u32 = u32::from_be_bytes(*b"dIn ");
    const STREAMS: u32 = u32::from_be_bytes(*b"stm#");
    const INPUT: u32 = u32::from_be_bytes(*b"inpt");
    const UID: u32 = u32::from_be_bytes(*b"uid ");
    const NAME: u32 = u32::from_be_bytes(*b"lnam");
    let devices = ids(SYSTEM_OBJECT, DEVICES, GLOBAL).ok_or("microphone list failed")?;
    let default = get(SYSTEM_OBJECT, DEFAULT_INPUT, 0u32);
    Ok(devices
        .into_iter()
        .filter(|&d| ids(d, STREAMS, INPUT).is_some_and(|s| !s.is_empty()))
        .filter_map(|d| {
            let id = string(d, UID);
            let name = string(d, NAME);
            (!id.is_empty()).then(|| InputDevice {
                name: if name.is_empty() { id.clone() } else { name },
                is_default: default == Some(d),
                id,
            })
        })
        .collect())
}

/// No capture backend on this OS, so there is nothing to choose.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn list_inputs() -> Result<Vec<InputDevice>, String> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_inputs_skip_monitors_and_mark_the_default() {
        use super::*;
        use crate::audio::pulse::{parse_sources, SourceInfo};
        let mut sources = parse_sources(include_str!("../../tests/fixtures/pactl/sources.json")).expect("fixture parses");
        sources.push(SourceInfo { name: "bare".into(), is_monitor: false, description: String::new() });
        let dev = |id: &str, name: &str, is_default| InputDevice { id: id.into(), name: name.into(), is_default };
        assert_eq!(
            pulse_inputs(&sources, "easyeffects_source"),
            [
                dev("alsa_input.pci-0000_00_00.0.analog-stereo", "Built-in Audio Analog Stereo", false),
                dev("easyeffects_source", "Easy Effects Source", true),
                dev("bare", "bare", false),
            ]
        );
    }
}
