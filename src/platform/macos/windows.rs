//! The windows on screen, from Quartz Window Services. Listing needs no permission; titles come only with Screen
//! Recording permission.
use super::pure::{window_row, CgWindow};
use crate::capture::windows::RawWin;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

type Entry = NSDictionary<NSString, AnyObject>;

fn value(d: &Entry, key: &str) -> Option<Retained<AnyObject>> {
    d.objectForKey(&NSString::from_str(key))
}

fn number(d: &Entry, key: &str) -> f64 {
    value(d, key).and_then(|v| v.downcast::<NSNumber>().ok()).map_or(0.0, |n| n.doubleValue())
}

fn text(d: &Entry, key: &str) -> String {
    value(d, key).and_then(|v| v.downcast::<NSString>().ok()).map_or_else(String::new, |s| s.to_string())
}

fn entry(d: &Entry) -> CgWindow {
    // the bounds are a dictionary of their own: X, Y, Width, Height
    let (w, h) = value(d, "kCGWindowBounds").map_or((0.0, 0.0), |b| {
        // SAFETY: the window server documents this value as a CFDictionary of string keys to numbers.
        let b: &Entry = unsafe { &*(Retained::as_ptr(&b).cast::<Entry>()) };
        (number(b, "Width"), number(b, "Height"))
    });
    CgWindow {
        number: number(d, "kCGWindowNumber") as u32,
        pid: number(d, "kCGWindowOwnerPID") as u32,
        owner: text(d, "kCGWindowOwnerName"),
        name: text(d, "kCGWindowName"),
        layer: number(d, "kCGWindowLayer") as i64,
        alpha: number(d, "kCGWindowAlpha"),
        w,
        h,
    }
}

fn query(option: CGWindowListOption, id: u32) -> Vec<CgWindow> {
    let Some(list) = CGWindowListCopyWindowInfo(option, id) else { return Vec::new() };
    // SAFETY: toll-free bridged: a CFArray of CFDictionary with CFString keys, alive as long as `list`.
    let list: &NSArray<Entry> = unsafe { &*(&raw const *list).cast() };
    list.iter().map(|d| entry(&d)).collect()
}

/// The windows on screen, front to back (minimised and hidden ones are not on screen).
pub fn list() -> Vec<RawWin> {
    let me = std::process::id();
    query(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements, 0).into_iter().map(|c| window_row(c, me)).collect()
}

/// The window `id` still exists, on screen or not.
pub fn exists(id: u32) -> bool {
    query(CGWindowListOption::OptionIncludingWindow, id).iter().any(|c| c.number == id)
}
