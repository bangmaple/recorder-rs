//! Other ffmpeg builds the user can download from the About page. What may be fetched is compiled in: pinned HTTPS
//! URLs with the size and SHA-256 of every archive and of the two programs taken out of it. An archive is verified
//! before it is unpacked, only the two named members are written (to names chosen here, so no archive path is used),
//! each is verified again, and again before this process first runs it. Any failure leaves the bundled or system
//! ffmpeg in use and is reported. Nothing here starts a download by itself.
use super::embed::{is_link, open_plain, private_dir, remove_strangers, Payload};
use crate::i18n::{tr, trf};
use crate::update::verify::{host_allowed, sha256_reader};
use crate::update::{CurlDownloader, Downloader};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// Every hop of a download must be on one of these.
pub const HOSTS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
    "www.gyan.dev",
    "ffmpeg.martin-riedl.de",
];
const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
/// How long a new ffmpeg may take to list its encoders (a first launch on macOS is slow).
const PROBE_LIMIT: Duration = Duration::from_secs(30);

/// One archive to download.
#[derive(Debug)]
pub struct Part {
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// One program inside one of the archives.
#[derive(Debug)]
pub struct Program {
    /// `ffmpeg` or `ffprobe`
    pub name: &'static str,
    pub part: usize,
    pub member: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

#[derive(Debug)]
pub struct Build {
    /// also its folder name
    pub id: &'static str,
    pub name: &'static str,
    pub licence: &'static str,
    pub contents: &'static str,
    pub parts: &'static [Part],
    pub programs: &'static [Program],
}

impl Build {
    pub fn host(&self) -> &'static str {
        self.parts.first().and_then(|p| p.url.split('/').nth(2)).unwrap_or("")
    }

    pub fn download_size(&self) -> u64 {
        self.parts.iter().map(|p| p.size).sum()
    }
}

/// The downloader for `HOSTS` (the updater's curl, with its own limits).
pub fn downloader() -> CurlDownloader {
    let mut d = CurlDownloader::default();
    (d.hosts, d.cap) = (HOSTS, MAX_ARCHIVE);
    d
}

/// The builds folder `<base>/<app>/ffmpeg` and what may be installed there.
#[derive(Clone)]
pub struct Store {
    pub base: PathBuf,
    pub app: &'static str,
    pub builds: &'static [Build],
}

/// The verified build this process runs.
#[derive(Debug)]
pub struct Active {
    pub id: &'static str,
    dir: PathBuf,
    /// per program: its name, the open (on Windows locked) file and what it looked like when verified
    held: Vec<(&'static str, File, Stamp)>,
}

type Stamp = (u64, Option<std::time::SystemTime>, u64);

fn stamp(m: &std::fs::Metadata) -> Stamp {
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(m);
    #[cfg(not(unix))]
    let ino = 0;
    (m.len(), m.modified().ok(), ino)
}

fn file_name(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

/// What `remove_strangers` keeps: only the names matter.
fn keep<'a>(programs: impl Iterator<Item = &'a str>) -> Vec<Payload> {
    programs.map(|p| Payload { name: if p == "ffmpeg" { FFMPEG } else { FFPROBE }, bytes: &[], sha256: "" }).collect()
}

const FFMPEG: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
const FFPROBE: &str = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };

impl Store {
    /// The real per-user folder and the builds of this system; `None` when there is no such folder.
    pub fn host() -> Option<Store> {
        #[cfg(windows)]
        let base = super::embed::local_app_data().ok()?;
        #[cfg(not(windows))]
        let base = super::paths::data_dir()?.parent()?.to_path_buf();
        Some(Store { base, app: super::paths::app_name(), builds: BUILDS })
    }

    fn root(&self) -> PathBuf {
        self.base.join(self.app).join("ffmpeg")
    }

    fn make(&self, leaf: &str) -> Result<PathBuf, String> {
        private_dir(&self.base, &Path::new(self.app).join("ffmpeg").join(leaf))
    }

    /// The build the user chose, whether or not it still verifies.
    pub fn installed(&self) -> Option<&'static Build> {
        let mut id = String::new();
        open_plain(&self.root().join("active"))?.take(128).read_to_string(&mut id).ok()?;
        self.builds.iter().find(|b| b.id == id)
    }

    /// Downloads, verifies, unpacks and selects `build`. `progress` gets the bytes downloaded so far. On any error the
    /// selection is what it was before.
    pub fn install(&self, build: &Build, fetch: &dyn Downloader, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<(), String> {
        self.make("")?;
        if matches!(&*CURRENT.lock().unwrap_or_else(|e| e.into_inner()), Some(Ok(Some(a))) if a.dir == self.root().join(build.id)) {
            return Err(tr("this build is in use; restart recorder-rs on another one before downloading it again").into_owned());
        }
        let work = self.make(&format!("{}.tmp", build.id))?;
        remove_strangers(&work, &[])?;
        let result = self.install_in(&work, build, fetch, cancel, progress);
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&work);
        }
        result
    }

    fn install_in(&self, work: &Path, build: &Build, fetch: &dyn Downloader, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<(), String> {
        let mut archives = Vec::new();
        let mut before = 0;
        for (i, part) in build.parts.iter().enumerate() {
            let dest = work.join(format!("archive{i}"));
            let last = fetch
                .fetch(part.url, part.size, &dest, cancel, &|n| progress(before + n))
                .map_err(|e| trf("download failed: {0}", &[&format!("{e:?}")]))?;
            if !host_allowed(&last, HOSTS) {
                return Err(tr("the download was redirected to an unknown host").into_owned());
            }
            let archive = crate::update::source::part_path(&dest);
            check(&archive, part.size, part.sha256).map_err(|e| trf("the downloaded archive {0}", &[&e]))?;
            archives.push(archive);
            before += part.size;
        }
        for p in build.programs {
            let archive = archives.get(p.part).ok_or(tr("bad build entry"))?;
            let out = work.join(file_name(p.name));
            unpack(archive, p, &out, cancel)?;
            check(&out, p.size, p.sha256).map_err(|e| format!("{} {e}", p.name))?;
        }
        for a in archives {
            std::fs::remove_file(a).map_err(|e| trf("cannot remove the archive: {0}", &[&e]))?;
        }
        // again: whatever appeared here during the download would be beside the program when it first runs
        remove_strangers(work, &keep(build.programs.iter().map(|p| p.name)))?;
        probe(&work.join(FFMPEG), cancel, PROBE_LIMIT)?;
        if cancel.load(Ordering::SeqCst) {
            return Err(tr("cancelled").into_owned());
        }
        let dir = self.make(build.id)?;
        remove_strangers(&dir, &[])?;
        std::fs::remove_dir(&dir).and_then(|()| std::fs::rename(work, &dir)).map_err(|e| trf("cannot put the build in place: {0}", &[&e]))?;
        let (part, active) = (self.root().join("active.part"), self.root().join("active"));
        let _ = std::fs::remove_file(&part);
        File::options()
            .write(true)
            .create_new(true)
            .open(&part)
            .and_then(|mut f| f.write_all(build.id.as_bytes()))
            .and_then(|()| std::fs::rename(&part, &active))
            .map_err(|e| trf("cannot select the build: {0}", &[&e]))
    }

    /// Deselects and deletes every downloaded build.
    pub fn remove(&self) -> Result<(), String> {
        self.make("")?; // refuses a linked parent folder before anything behind it is deleted
        match std::fs::remove_file(self.root().join("active")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(trf("cannot remove the selection: {0}", &[&e])),
            _ => {}
        }
        for b in self.builds {
            delete_folder(&self.root().join(format!("{}.tmp", b.id)))?;
        }
        self.delete_others(None)
    }

    /// Deletes the folders of the builds other than `keep`; never through a link.
    fn delete_others(&self, keep: Option<&str>) -> Result<(), String> {
        for b in self.builds.iter().filter(|b| Some(b.id) != keep) {
            delete_folder(&self.root().join(b.id))?;
        }
        Ok(())
    }

    /// Verifies the chosen build; `Ok(None)` when none is chosen. Holds the files open for as long as the answer lives.
    pub fn open(&self) -> Result<Option<Active>, String> {
        let Some(build) = self.installed() else { return Ok(None) };
        let dir = self.make(build.id)?;
        remove_strangers(&dir, &keep(build.programs.iter().map(|p| p.name)))?;
        let _ = self.delete_others(Some(build.id));
        let mut held = Vec::new();
        for p in build.programs {
            let mut file = open_plain(&dir.join(file_name(p.name))).ok_or_else(|| trf("{0}: {1} is missing", &[&build.name, &p.name]))?;
            let meta = file.metadata().map_err(|e| e.to_string())?;
            if meta.len() != p.size || sha256_reader(&mut file).map_err(|e| format!("{e:?}"))? != p.sha256 {
                return Err(trf("{0}: {1} was changed after it was installed", &[&build.name, &p.name]));
            }
            held.push((p.name, file, stamp(&meta)));
        }
        Ok(Some(Active { id: build.id, dir, held }))
    }
}

impl Active {
    /// The program `name`, after checking again that the folder holds only the verified files, unchanged.
    pub fn program(&self, name: &str) -> Result<Option<PathBuf>, String> {
        if !self.held.iter().any(|(n, ..)| *n == name) {
            return Ok(None);
        }
        let meta = std::fs::symlink_metadata(&self.dir).map_err(|_| tr("the downloaded build is gone").into_owned())?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(tr("the folder of the downloaded build was replaced").into_owned());
        }
        remove_strangers(&self.dir, &keep(self.held.iter().map(|(n, ..)| *n)))?;
        for (n, _, seen) in &self.held {
            let now = std::fs::symlink_metadata(self.dir.join(file_name(n))).map_err(|_| trf("the downloaded {0} is gone", &[&n]))?;
            if !now.is_file() || stamp(&now) != *seen {
                return Err(trf("the downloaded {0} was changed", &[&n]));
            }
        }
        Ok(Some(self.dir.join(file_name(name))))
    }
}

/// Deletes `dir` and its content if it is a real folder.
fn delete_folder(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {
            std::fs::remove_dir_all(dir).map_err(|e| trf("cannot delete {0} (still running?): {1}", &[&dir.display(), &e]))
        }
        _ => Ok(()),
    }
}

/// `path` is a plain file of exactly `size` bytes with that SHA-256.
fn check(path: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let mut f = open_plain(path).ok_or(tr("is missing or not a plain file"))?;
    if f.metadata().map_err(|e| e.to_string())?.len() != size {
        return Err(tr("has the wrong size").into_owned());
    }
    if sha256_reader(&mut f).map_err(|e| format!("{e:?}"))? != sha256 {
        return Err(tr("does not match its SHA-256").into_owned());
    }
    Ok(())
}

/// The system's own tar (GNU tar, or bsdtar on Windows and macOS, which also reads zip), never one found on `PATH`.
/// GNU tar runs `xz` for a `.tar.xz` by name, so `tar_command` also fixes the child's `PATH`.
fn tar_program() -> PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32").join("tar.exe")
    }
    #[cfg(not(windows))]
    {
        let usr = PathBuf::from("/usr/bin/tar");
        if usr.exists() { usr } else { PathBuf::from("/bin/tar") }
    }
}

/// Prints the one member `member` of `archive` to stdout.
fn tar_command(archive: &Path, member: &str) -> Command {
    let mut cmd = Command::new(tar_program());
    // GNU tar would read `host:file` as a file on another machine, and looks for `xz` on `PATH`
    #[cfg(target_os = "linux")]
    cmd.arg("--force-local").env("PATH", "/usr/bin:/bin");
    cmd.arg("-xOf").arg(archive).arg("--").arg(member).env_remove("TAR_OPTIONS").env_remove("XZ_OPT").env_remove("XZ_DEFAULTS");
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd
}

/// Writes the one member `p.member` to the new file `out` through a pipe (`-O`): tar creates nothing on disk, so no
/// path or link inside the archive can matter. Never more than `p.size` bytes.
fn unpack(archive: &Path, p: &Program, out: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o700);
    let mut file = o.open(out).map_err(|e| trf("cannot write {0}: {1}", &[&p.name, &e]))?;
    let mut cmd = tar_command(archive, p.member);
    let mut child = super::process::no_window(&mut cmd).spawn().map_err(|e| trf("cannot start tar: {0}", &[&e]))?;
    let mut pipe = child.stdout.take().ok_or(tr("cannot read from tar"))?.take(p.size + 1);
    let mut buf = vec![0u8; 64 * 1024];
    let copied = loop {
        if cancel.load(Ordering::SeqCst) {
            break Err(tr("cancelled").into_owned());
        }
        match pipe.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                if let Err(e) = file.write_all(&buf[..n]) {
                    break Err(trf("cannot write {0}: {1}", &[&p.name, &e]));
                }
            }
            Err(e) => break Err(trf("cannot unpack {0}: {1}", &[&p.name, &e])),
        }
    };
    let over = pipe.limit() == 0;
    drop(pipe);
    if copied.is_err() || over {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    copied?;
    if over {
        return Err(trf("{0} has the wrong size", &[&p.name]));
    }
    if !status.success() {
        return Err(trf("cannot unpack {0}: the archive does not hold it", &[&p.name]));
    }
    Ok(())
}

/// The new ffmpeg has to start here and encode what the app needs, within `limit` and unless cancelled.
fn probe(ffmpeg: &Path, cancel: &AtomicBool, limit: Duration) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-encoders"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    super::process::no_window(&mut cmd);
    let mut tries = 0;
    let mut child = loop {
        match cmd.spawn() {
            // a process forked by another thread can hold the just written file open for a moment
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            done => break done.map_err(|e| trf("the new ffmpeg does not start: {0}", &[&e]))?,
        }
    };
    // read on a thread: a full pipe must not stall the child, and a grandchild holding it must not stall us
    let pipe = child.stdout.take().ok_or(tr("cannot read from the new ffmpeg"))?;
    let (send, out) = mpsc::channel();
    std::thread::spawn(move || {
        let mut list = Vec::new();
        let _ = pipe.take(1 << 20).read_to_end(&mut list);
        let _ = send.send(list);
    });
    let start = Instant::now();
    let status = loop {
        let why = if cancel.load(Ordering::SeqCst) {
            tr("cancelled")
        } else if start.elapsed() > limit {
            tr("the new ffmpeg did not answer in time")
        } else {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(20)),
            }
            continue;
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(why.into());
    };
    let list = out.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let list = String::from_utf8_lossy(&list);
    let has = |name: &str| list.split_whitespace().any(|w| w == name);
    if !status.success() || !has("aac") || !(has("libx264") || has("libopenh264")) {
        return Err(tr("the new ffmpeg does not run or lacks the AAC or H.264 encoder").into_owned());
    }
    Ok(())
}

/// What this process runs: `None` until first asked, then fixed. A newly installed build is used after a restart.
static CURRENT: Mutex<Option<Result<Option<Active>, String>>> = Mutex::new(None);

/// The downloaded `ffmpeg` / `ffprobe` to run instead of the bundled or system one; `None` to keep that one (also when
/// the downloaded build fails its checks, see `problem`).
pub fn program(name: &str) -> Option<OsString> {
    if name != "ffmpeg" && name != "ffprobe" {
        return None;
    }
    let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    let state = current.get_or_insert_with(|| Store::host().map_or(Ok(None), |s| s.open()));
    let found = match state {
        Ok(Some(active)) => active.program(name),
        _ => return None,
    };
    match found {
        Ok(p) => p.map(PathBuf::into_os_string),
        Err(e) => {
            *state = Err(e);
            None
        }
    }
}

/// Why the chosen build is not in use in this process.
pub fn problem() -> Option<String> {
    match &*CURRENT.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(Err(e)) => Some(e.clone()),
        _ => None,
    }
}

/// Lets go of the files before they are deleted: this process is back on the bundled or system ffmpeg.
pub fn release() {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(None));
}

// ---- the pins (fetched and hashed 2026-12-23; BtbN: a month-end tag, which is kept for two years) ----
// Above each archive: the publisher's checksum file and the value it gave on 2026-12-23, equal to the pin. The sizes
// and the program hashes are ours, from the verified archives; no publisher lists those.
#[cfg(all(windows, target_arch = "x86_64"))]
pub const BUILDS: &[Build] = &[
    Build {
        id: "gyan-essentials-9.1",
        name: "gyan.dev 9.1 essentials",
        licence: "GPL v3",
        contents: "Smaller than the full build; no transcription (whisper)", // tr
        parts: &[
            // https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip.sha256
            //   b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd
            Part { url: "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip", size: 119467219, sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg-9.1-essentials_build/bin/ffmpeg.exe", size: 110590976, sha256: "ed8f66cb877087a96f5bbb40a2944f0e764f2ad8870d5cb647360d912e62bc07" },
            Program { name: "ffprobe", part: 0, member: "ffmpeg-9.1-essentials_build/bin/ffprobe.exe", size: 110374912, sha256: "df0199f606faa88e9ad192732a7c3987acfb647663534c297772e17730611a08" },
        ],
    },
    Build {
        id: "btbn-lgpl-9.1",
        name: "BtbN 9.1 LGPL",
        licence: "LGPL v3",
        contents: "No x264 or x265: without a GPU encoder only H.264 (OpenH264) records", // tr
        parts: &[
            // https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/checksums.sha256
            //   b6542fbb6d391bab3c52f77210e2403b3804b90241c3099f8497d8f4ca772536
            Part { url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-9.1.zip", size: 178485182, sha256: "b6542fbb6d391bab3c52f77210e2403b3804b90241c3099f8497d8f4ca772536" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-9.1/bin/ffmpeg.exe", size: 138398208, sha256: "4924d3c588793824472614caa2f081bdf59c76bcec7fd9f2943b5a70858f6722" },
            Program { name: "ffprobe", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-9.1/bin/ffprobe.exe", size: 138182656, sha256: "e37e57a0d53700409361302f3559ea75e410786eaaf5962020e90a04dda739d8" },
        ],
    },
];
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const BUILDS: &[Build] = &[
    Build {
        id: "btbn-gpl-9.1",
        name: "BtbN 9.1 GPL",
        licence: "GPL v3",
        contents: "x264, x265, SVT-AV1 and GPU encoders; no transcription (whisper)", // tr
        parts: &[
            // https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/checksums.sha256
            //   1baa4ab43583a6c9882e7c7e61ed3bf16f8f09254c9a4265d616c30fe1fdf173
            Part { url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1.tar.xz", size: 64532092, sha256: "1baa4ab43583a6c9882e7c7e61ed3bf16f8f09254c9a4265d616c30fe1fdf173" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1/bin/ffmpeg", size: 179052144, sha256: "91e5b1045b9cd1f7d5449307f5b10d4a1a149ddd750af1ce1402127463c1c3e2" },
            Program { name: "ffprobe", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1/bin/ffprobe", size: 178802224, sha256: "0a494e9faf6ece4df666acf9668c162748b2e7383f9bad3aabcdea539d51046d" },
        ],
    },
    Build {
        id: "btbn-lgpl-9.1",
        name: "BtbN 9.1 LGPL",
        licence: "LGPL v3",
        contents: "No x264 or x265: without a GPU encoder only H.264 (OpenH264) records", // tr
        parts: &[
            // https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/checksums.sha256
            //   bf268ec74d429d326b1aabcce78012d463f383ada0a2d1c438f9343a753cb1d6
            Part { url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n9.1-7-gb19b76de55-linux64-lgpl-9.1.tar.xz", size: 58722972, sha256: "bf268ec74d429d326b1aabcce78012d463f383ada0a2d1c438f9343a753cb1d6" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-linux64-lgpl-9.1/bin/ffmpeg", size: 145953296, sha256: "1d77103db4f2876f9016f76e2ed1a36e75655eefda8e8bcdf003898116b2e341" },
            Program { name: "ffprobe", part: 0, member: "ffmpeg-n9.1-7-gb19b76de55-linux64-lgpl-9.1/bin/ffprobe", size: 145711568, sha256: "9381ded3881598b5bc2a3fd0ac573081c1a42ba9e7ae2ba93cb22eee1d3a2965" },
        ],
    },
];
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub const BUILDS: &[Build] = &[
    Build {
        id: "martin-riedl-9.1",
        name: "martin-riedl.de 9.1",
        licence: "GPL v3",
        contents: "x264, x265, SVT-AV1 and VideoToolbox; no transcription (whisper)", // tr
        parts: &[
            // https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffmpeg.zip.sha256
            //   35b3d82cccc2c1d644d49d15f5e57eb913a08ef68f798042c90eecec62c51f1e
            Part { url: "https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffmpeg.zip", size: 34064287, sha256: "35b3d82cccc2c1d644d49d15f5e57eb913a08ef68f798042c90eecec62c51f1e" },
            // https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffprobe.zip.sha256
            //   41ca7b7cba7992e33f1da3f1bf54db8ec103a4d387b1bfac3162062e8b1074ad
            Part { url: "https://ffmpeg.martin-riedl.de/download/macos/amd64/1795212433_9.1/ffprobe.zip", size: 33959464, sha256: "41ca7b7cba7992e33f1da3f1bf54db8ec103a4d387b1bfac3162062e8b1074ad" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg", size: 95329264, sha256: "1d6e304464619a50c36dfc9a6a2f08bc124cef7f7901fa66158b9d5df1da9be2" },
            Program { name: "ffprobe", part: 1, member: "ffprobe", size: 95121072, sha256: "08628babfba2b69c83f5071586d75207feb698594304e4bee0c5c134a258f1d1" },
        ],
    },
];
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const BUILDS: &[Build] = &[
    Build {
        id: "martin-riedl-9.1",
        name: "martin-riedl.de 9.1",
        licence: "GPL v3",
        contents: "x264, x265, SVT-AV1 and VideoToolbox; no transcription (whisper)", // tr
        parts: &[
            // https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffmpeg.zip.sha256
            //   1f66e9a690a7f1c9e60b012379f8869c11818d1797f45b21dbb2f2564ba61ae1
            Part { url: "https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffmpeg.zip", size: 28623086, sha256: "1f66e9a690a7f1c9e60b012379f8869c11818d1797f45b21dbb2f2564ba61ae1" },
            // https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffprobe.zip.sha256
            //   6ef2df5f575042923a28537ab37adf936f28bf3e7b85de23a1447ed447ec1dbd
            Part { url: "https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffprobe.zip", size: 28541295, sha256: "6ef2df5f575042923a28537ab37adf936f28bf3e7b85de23a1447ed447ec1dbd" },
        ],
        programs: &[
            Program { name: "ffmpeg", part: 0, member: "ffmpeg", size: 66848272, sha256: "bc18dd239c4e699e080f0d92d3707004a160da54e12f8d4946e4145080143d40" },
            Program { name: "ffprobe", part: 1, member: "ffprobe", size: 66656944, sha256: "9f0f5582b5d59c26279309b71fa8d7e2cec23910a2dfb0212e6724f2e18a521d" },
        ],
    },
];
#[cfg(not(any(all(any(windows, target_os = "linux"), target_arch = "x86_64"), target_os = "macos")))]
pub const BUILDS: &[Build] = &[];

#[cfg(all(test, unix))]
#[path = "ffmpeg_builds_tests.rs"]
mod tests;
