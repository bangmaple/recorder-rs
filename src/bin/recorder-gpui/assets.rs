//! The icons of `ui/icons/`, served to gpui's `svg()` and to gpui-component's widgets (built without their own).

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! svg {
    ($name:literal) => {
        (
            concat!("icons/", $name, ".svg"),
            include_bytes!(concat!("../../../ui/icons/", $name, ".svg")).as_slice(),
        )
    };
}

const FILES: &[(&str, &[u8])] = &[
    svg!("monitor"),
    svg!("square-dashed"),
    svg!("app-window"),
    svg!("hdmi-port"),
    svg!("gamepad-2"),
    svg!("webcam"),
    svg!("volume-2"),
    svg!("mic"),
    svg!("mouse-pointer-click"),
    svg!("type"),
    svg!("pause"),
    svg!("play"),
    svg!("camera"),
    svg!("house"),
    svg!("settings"),
    svg!("film"),
    svg!("audio-lines"),
    svg!("scissors"),
    svg!("info"),
    svg!("users"),
    svg!("bot"),
    svg!("folder-open"),
    svg!("download"),
    svg!("x"),
    svg!("chevron-down"),
    svg!("chevron-left"),
    svg!("plus"),
    svg!("split"),
    svg!("rotate-ccw"),
    // struck-through: an off toggle
    svg!("mic-off"),
    svg!("volume-x"),
    svg!("video-off"),
    svg!("settings-off"),
    // only asked for by gpui-component
    svg!("chevron-right"),
    svg!("check"),
    svg!("eye"),
    svg!("eye-off"),
    svg!("inbox"),
    svg!("window-close"),
    svg!("window-maximize"),
    svg!("window-minimize"),
    svg!("window-restore"),
    // gpui-component's name for the `x` icon
    ("icons/close.svg", include_bytes!("../../../ui/icons/x.svg")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

macro_rules! icons {
    ($($icon:ident => $name:literal,)*) => {
        /// The app's own icons (`ui/icons.slint`); draw one with `svg().path(icon.path())`.
        #[allow(dead_code)] // the pages that draw them are not built yet
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon {
            $($icon,)*
        }

        #[allow(dead_code)]
        impl Icon {
            pub const ALL: &[Icon] = &[$(Icon::$icon,)*];

            pub fn path(self) -> &'static str {
                match self {
                    $(Icon::$icon => concat!("icons/", $name, ".svg"),)*
                }
            }
        }
    };
}

icons! {
    Monitor => "monitor",
    SquareDashed => "square-dashed",
    AppWindow => "app-window",
    HdmiPort => "hdmi-port",
    Gamepad2 => "gamepad-2",
    Webcam => "webcam",
    Volume2 => "volume-2",
    Mic => "mic",
    MousePointerClick => "mouse-pointer-click",
    Type => "type",
    Pause => "pause",
    Play => "play",
    Camera => "camera",
    House => "house",
    Settings => "settings",
    Film => "film",
    AudioLines => "audio-lines",
    Scissors => "scissors",
    Info => "info",
    Users => "users",
    Bot => "bot",
    FolderOpen => "folder-open",
    Download => "download",
    X => "x",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    Plus => "plus",
    Eye => "eye",
    Split => "split",
    RotateCcw => "rotate-ccw",
    MicOff => "mic-off",
    VolumeX => "volume-x",
    VideoOff => "video-off",
    SettingsOff => "settings-off",
}
