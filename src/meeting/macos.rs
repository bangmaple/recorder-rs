//! macOS: who records from the microphone, from CoreAudio's process objects (`kAudioHardwarePropertyProcessObjectList`
//! and `kAudioProcessPropertyIsRunningInput`, present in the macOS 14 SDKs and later). Reading them captures nothing
//! and asks for no permission. On an older system the list query fails and nobody is seen.
//!
//! Not reached by the app yet: `Capability::MeetingCapture` is off on macOS until there is a capture backend.

use super::{Capture, Sources};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

pub(crate) const SYSTEM_OBJECT: u32 = 1;
pub(crate) const GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const PROCESS_LIST: u32 = u32::from_be_bytes(*b"prs#");
const PID: u32 = u32::from_be_bytes(*b"ppid");
const BUNDLE_ID: u32 = u32::from_be_bytes(*b"pbid");
const RUNNING_INPUT: u32 = u32::from_be_bytes(*b"piri");
const UTF8: u32 = 0x0800_0100;

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(id: u32, a: *const Address, qsize: u32, q: *const c_void, size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(id: u32, a: *const Address, qsize: u32, q: *const c_void, size: *mut u32, data: *mut c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringGetCString(s: *const c_void, buf: *mut c_char, len: isize, encoding: u32) -> u8;
    fn CFRelease(o: *const c_void);
}

fn address(selector: u32, scope: u32) -> Address {
    Address { selector, scope, element: 0 }
}

pub(crate) fn get<T: Copy>(id: u32, selector: u32, mut value: T) -> Option<T> {
    let mut size = std::mem::size_of::<T>() as u32;
    // SAFETY: `value` is a plain value of exactly `size` bytes that CoreAudio writes into.
    let r = unsafe { AudioObjectGetPropertyData(id, &address(selector, GLOBAL), 0, null(), &mut size, (&mut value as *mut T).cast()) };
    (r == 0).then_some(value)
}

/// A property that is a list of object ids. None: the object has no such property.
pub(crate) fn ids(id: u32, selector: u32, scope: u32) -> Option<Vec<u32>> {
    let a = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: only `size` is written.
    if unsafe { AudioObjectGetPropertyDataSize(id, &a, 0, null(), &mut size) } != 0 {
        return None;
    }
    let mut ids = vec![0u32; size as usize / 4];
    // SAFETY: `ids` holds `size` bytes; CoreAudio writes at most that and returns the length it wrote.
    if unsafe { AudioObjectGetPropertyData(id, &a, 0, null(), &mut size, ids.as_mut_ptr().cast()) } != 0 {
        return None;
    }
    ids.truncate(size as usize / 4);
    Some(ids)
}

/// None: this system has no process objects (before macOS 14).
fn processes() -> Option<Vec<u32>> {
    ids(SYSTEM_OBJECT, PROCESS_LIST, GLOBAL)
}

/// A CFString property, empty when the object has none.
pub(crate) fn string(id: u32, selector: u32) -> String {
    let Some(s) = get::<*const c_void>(id, selector, null()).filter(|s| !s.is_null()) else { return String::new() };
    let mut buf: [c_char; 256] = [0; 256];
    // SAFETY: `s` is a CFString this call owns (released once); `buf` is 256 bytes and NUL-terminated on success.
    unsafe {
        let ok = CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as isize, UTF8) != 0;
        CFRelease(s);
        if ok { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() } else { String::new() }
    }
}

pub struct CoreAudioSources;

impl Sources for CoreAudioSources {
    fn mic_users(&self) -> Vec<super::MicUser> {
        Vec::new()
    }
    fn processes(&self) -> Vec<super::Proc> {
        Vec::new()
    }
    fn windows(&self) -> Vec<super::Win> {
        Vec::new()
    }
    fn captures(&self) -> Option<Vec<Capture>> {
        let running = processes().unwrap_or_default().into_iter().filter(|&id| get(id, RUNNING_INPUT, 0u32).is_some_and(|v| v != 0));
        Some(running.map(|id| Capture { pid: get(id, PID, 0i32).map_or(0, |p| p.max(0) as u32), name: string(id, BUNDLE_ID) }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_list_is_readable_without_a_permission() {
        let ids = processes().expect("macOS 14 or later");
        let named = ids.iter().filter(|&&id| !string(id, BUNDLE_ID).is_empty() && get(id, PID, 0i32).is_some()).count();
        let inputs = CoreAudioSources.captures().unwrap();
        println!("{} process objects, {named} with a bundle id, recording now: {inputs:?}", ids.len());
    }
}
