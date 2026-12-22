//! Device recording without a toolkit: lists dshow devices on a worker only when the dialog opens, reads the formats and
//! one still frame of the chosen video device, and hands back what to save on OK. The front end draws `DeviceModel`,
//! saves `Chosen` and feeds every `DeviceEvent` to `apply`.

use crate::capture::dshow::{self, default_format, preselect_audio, DevEntry, DevKind, PREVIEW_H, PREVIEW_W};
use crate::control::activity::sanitize;
use crate::engine::ffmpeg::ffmpeg_program;
use crate::engine::ffmpeg_args::dshow_input;
use crate::i18n::tr;
use crate::settings::{DevFmt, Settings};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

pub type Rgba = Result<Vec<u8>, String>;

/// The children the dialog starts; tests swap in fakes.
#[derive(Clone, Copy)]
pub struct Deps {
    pub list: fn(&str, &AtomicBool) -> Result<Vec<DevEntry>, String>,
    pub options: fn(&str, &str, &AtomicBool) -> Result<Vec<DevFmt>, String>,
    pub preview: fn(&str, &str, Option<&DevFmt>, &AtomicBool) -> Rgba,
}

pub const REAL: Deps = Deps { list: dshow::list_devices, options: dshow::list_options, preview: dshow::preview_rgba };

/// One ffmpeg at a time: a worker holds this from before its first child until its last one is gone.
static SLOT: Mutex<()> = Mutex::new(());

pub fn label(name: &str) -> String {
    sanitize(name, 80)
}

pub fn fmt_label(f: &DevFmt) -> String {
    format!("{}×{} · {} fps · {}", f.w, f.h, f.fps, f.codec)
}

/// What the dialog shows.
#[derive(Default)]
pub struct DeviceModel {
    pub open: bool,
    pub working: bool,
    pub videos: Vec<String>,
    pub audios: Vec<String>,
    pub formats: Vec<String>,
    pub video_index: i32,
    pub format_index: i32,
    pub audio_index: i32,
    /// RGBA, `PREVIEW_W` x `PREVIEW_H`
    pub preview: Option<Vec<u8>>,
    pub status: String,
}

/// What was written since the last `take_changes`: the lists and the picture (the other fields are always read).
#[derive(Default)]
pub struct DeviceChanges {
    pub videos: bool,
    pub audios: bool,
    pub formats: bool,
    /// The picture, or the lack of one.
    pub preview: bool,
}

/// What a worker found; `gen` says which request it answers.
pub enum DeviceEvent {
    Listed(u64, Result<Vec<DevEntry>, String>),
    Options(u64, Result<Vec<DevFmt>, String>, Option<DevFmt>, Rgba),
    Preview(u64, Rgba),
}

pub type DevicePost = Arc<dyn Fn(DeviceEvent) -> bool + Send + Sync>;

/// What OK saves.
pub struct Chosen {
    pub video: String,
    pub audio: Option<String>,
    pub format: Option<DevFmt>,
    pub name: String,
}

pub struct DevicePicker {
    pub model: DeviceModel,
    pub deps: Deps,
    videos: Vec<DevEntry>,
    audios: Vec<DevEntry>,
    formats: Vec<DevFmt>,
    /// friendly name of the saved video device, for the summary line
    pub name: Option<String>,
    /// bumped by every listing and device change; a worker result from an older generation is dropped
    gen: u64,
    /// the running worker's kill flag; every new generation sets it, so the old ffmpeg dies at once
    kill: Arc<AtomicBool>,
    changes: DeviceChanges,
}

impl Default for DevicePicker {
    fn default() -> Self {
        DevicePicker { model: Default::default(), deps: REAL, videos: Vec::new(), audios: Vec::new(), formats: Vec::new(), name: None, gen: 0, kill: Default::default(), changes: Default::default() }
    }
}

impl DevicePicker {
    pub fn take_changes(&mut self) -> DeviceChanges {
        std::mem::take(&mut self.changes)
    }

    /// Kills the running ffmpeg and makes its result stale.
    pub fn next_gen(&mut self) -> u64 {
        std::mem::replace(&mut self.kill, Arc::new(AtomicBool::new(false))).store(true, SeqCst);
        self.gen += 1;
        self.gen
    }

    pub fn kill_flag(&self) -> Arc<AtomicBool> {
        self.kill.clone()
    }

    fn set_preview(&mut self, p: Option<Vec<u8>>) {
        self.model.preview = p;
        self.changes.preview = true;
    }

    fn set_formats(&mut self, f: Vec<String>) {
        self.model.formats = f;
        self.changes.formats = true;
    }

    /// Opens the dialog and lists devices on a worker.
    pub fn open(&mut self, post: &DevicePost) {
        self.model.open = true;
        self.model.working = true;
        self.set_preview(None);
        self.model.status = tr("Looking for devices…").into_owned();
        let gen = self.next_gen();
        let (deps, kill, post) = (self.deps, self.kill_flag(), post.clone());
        let spawned = std::thread::Builder::new()
            .name("dshow-list".into())
            .spawn(move || {
                let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
                let r = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.list)(ffmpeg_program(), &kill) };
                post(DeviceEvent::Listed(gen, r));
            })
            .is_ok();
        if !spawned {
            self.model.working = false;
            self.model.status = tr("Could not list devices").into_owned();
        }
    }

    pub fn apply(&mut self, ev: DeviceEvent, saved: &Settings, post: &DevicePost) {
        match ev {
            DeviceEvent::Listed(gen, r) if gen == self.gen => self.listed(r, saved, post),
            DeviceEvent::Options(gen, formats, pick, png) if gen == self.gen => {
                let f = formats.unwrap_or_default();
                self.set_formats(f.iter().map(fmt_label).collect());
                self.model.format_index = pick.and_then(|p| f.iter().position(|x| *x == p)).map_or(-1, |x| x as i32);
                self.formats = f;
                self.shown(png);
            }
            DeviceEvent::Preview(gen, png) if gen == self.gen => self.shown(png),
            _ => {}
        }
    }

    /// A row of the dialog was picked: 0 the video device, 1 the format, else the audio device.
    pub fn picked(&mut self, row: i32, i: i32, saved: &Settings, post: &DevicePost) {
        match row {
            0 => {
                self.model.video_index = i;
                self.load_video(i, None, saved, post);
            }
            1 => {
                self.model.format_index = i;
                self.load_preview(i, post);
            }
            _ => self.model.audio_index = i,
        }
    }

    fn listed(&mut self, r: Result<Vec<DevEntry>, String>, saved: &Settings, post: &DevicePost) {
        let all = match r {
            Ok(a) => a,
            Err(e) => {
                self.model.working = false;
                self.model.status = e;
                return;
            }
        };
        let (videos, audios): (Vec<DevEntry>, Vec<DevEntry>) = all.into_iter().partition(|e| e.kind == DevKind::Video);
        let vi = saved.device_video.as_ref().and_then(|a| videos.iter().position(|v| &v.alt == a));
        self.model.videos = videos.iter().map(|v| label(&v.name)).collect();
        self.model.audios = std::iter::once(tr("None").into_owned()).chain(audios.iter().map(|a| label(&a.name))).collect();
        self.changes.videos = true;
        self.changes.audios = true;
        self.set_formats(Vec::new());
        self.model.format_index = -1;
        let ai = saved.device_audio.as_ref().and_then(|a| audios.iter().position(|x| &x.alt == a));
        self.name = vi.map(|i| label(&videos[i].name));
        self.videos = videos;
        self.audios = audios;
        self.formats.clear();
        if self.videos.is_empty() {
            self.model.video_index = -1;
            self.model.audio_index = 0;
            self.model.working = false;
            self.model.status = tr("No capture device found. Connect one and press Refresh").into_owned();
            return;
        }
        let i = vi.unwrap_or(0) as i32;
        self.model.video_index = i;
        self.load_video(i, ai.map(|a| a as i32 + 1), saved, post);
    }

    /// Device `i` chosen: its audio partner, then formats and a still frame on a worker.
    fn load_video(&mut self, i: i32, audio: Option<i32>, saved: &Settings, post: &DevicePost) {
        let Some(v) = self.videos.get(i.max(0) as usize).cloned() else { return };
        let a = audio.unwrap_or_else(|| preselect_audio(&v.name, &self.audios).map_or(0, |x| x as i32 + 1));
        self.model.audio_index = a;
        self.set_preview(None);
        if let Err(e) = dshow_input(&v.alt, None) {
            self.model.working = false;
            self.model.status = format!("{} ({e})", tr("This device cannot be used; pick another one"));
            return;
        }
        self.model.working = true;
        self.model.status = tr("Reading the device…").into_owned();
        let saved_fmt = saved.device_format.clone().filter(|_| saved.device_video.as_deref() == Some(v.alt.as_str()));
        let gen = self.next_gen();
        let (deps, kill, post) = (self.deps, self.kill_flag(), post.clone());
        let _ = std::thread::Builder::new().name("dshow-options".into()).spawn(move || {
            let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
            let formats = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.options)(ffmpeg_program(), &v.alt, &kill) };
            let pick = formats.as_ref().ok().and_then(|f| saved_fmt.filter(|s| f.contains(s)).or_else(|| default_format(f)));
            let png = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.preview)(ffmpeg_program(), &v.alt, pick.as_ref(), &kill).and_then(checked) };
            post(DeviceEvent::Options(gen, formats, pick, png));
        });
    }

    fn load_preview(&mut self, fi: i32, post: &DevicePost) {
        let (v, f) = (self.videos.get(self.model.video_index.max(0) as usize).cloned(), self.formats.get(fi.max(0) as usize).cloned());
        let Some(v) = v else { return };
        self.model.working = true;
        let gen = self.next_gen();
        let (deps, kill, post) = (self.deps, self.kill_flag(), post.clone());
        let _ = std::thread::Builder::new().name("dshow-preview".into()).spawn(move || {
            let _slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
            let png = if kill.load(SeqCst) { Err("cancelled".into()) } else { (deps.preview)(ffmpeg_program(), &v.alt, f.as_ref(), &kill).and_then(checked) };
            post(DeviceEvent::Preview(gen, png));
        });
    }

    fn shown(&mut self, png: Rgba) {
        self.model.working = false;
        match png {
            Ok(px) => {
                self.set_preview(Some(px));
                self.model.status.clear();
            }
            Err(e) => {
                self.set_preview(None);
                self.model.status = e;
            }
        }
    }

    /// OK: refuses a device whose name ffmpeg cannot take (visible message, dialog stays), else closes and returns
    /// what to save.
    pub fn ok(&mut self) -> Option<Chosen> {
        let a = self.model.audio_index;
        let v = self.videos.get(self.model.video_index.max(0) as usize).cloned()?;
        let a = if a > 0 { self.audios.get(a as usize - 1).cloned() } else { None };
        let format = self.formats.get(self.model.format_index.max(0) as usize).cloned().filter(|_| self.model.format_index >= 0);
        if dshow_input(&v.alt, a.as_ref().map(|a| a.alt.as_str())).is_err() {
            self.model.status = tr("This device cannot be used; pick another one").into_owned();
            return None;
        }
        let name = label(&v.name);
        self.name = Some(name.clone());
        self.next_gen();
        self.model.open = false;
        Some(Chosen { video: v.alt, audio: a.map(|a| a.alt), format, name })
    }

    pub fn cancel(&mut self) {
        self.next_gen();
        self.model.open = false;
    }
}

fn checked(rgba: Vec<u8>) -> Rgba {
    if rgba.len() != (PREVIEW_W * PREVIEW_H * 4) as usize {
        return Err("bad preview frame".into()); // tr
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: DevKind) -> DevEntry {
        DevEntry { name: name.into(), alt: format!("@{name}"), kind }
    }

    #[test]
    fn stale_device_result_is_dropped() {
        let post: DevicePost = Arc::new(|_| true);
        let mut p = DevicePicker::default();
        let old = p.kill_flag();
        let stale = p.next_gen();
        let now = p.next_gen();
        assert!(old.load(SeqCst) && !p.kill_flag().load(SeqCst));
        let saved = Settings::default();
        p.apply(DeviceEvent::Listed(stale, Ok(vec![entry("Cam", DevKind::Video)])), &saved, &post);
        p.apply(DeviceEvent::Preview(stale, Err("late".into())), &saved, &post);
        assert!(p.model.videos.is_empty() && p.model.status.is_empty());
        p.apply(DeviceEvent::Listed(now, Ok(Vec::new())), &saved, &post);
        assert_eq!((p.model.video_index, p.model.working), (-1, false));
        assert!(!p.model.status.is_empty());
    }
}
