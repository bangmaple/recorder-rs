//! Local fixtures only: the "downloads" are archives made here, the "ffmpeg" a shell script.
use super::*;
use crate::update::verify::sha256_hex;
use crate::update::UpdateError;

const GOOD: &str = "#!/bin/sh\necho ' A..... aac'\necho ' V..... libx264'\n";
const URL: &str = "https://github.com/o/r/a.tar";

struct Fake(Vec<u8>, &'static str);

impl Downloader for Fake {
    fn fetch(&self, _: &str, _: u64, dest: &Path, _: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        std::fs::write(crate::update::source::part_path(dest), &self.0).unwrap();
        progress(self.0.len() as u64);
        Ok(self.1.into())
    }
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rs-ffbuild-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A tar of `b/ffmpeg` and `b/ffprobe` with these contents; `extra` shapes the source folder before packing.
fn tar_of(dir: &Path, ffmpeg: &str, extra: &dyn Fn(&Path)) -> Vec<u8> {
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("b")).unwrap();
    std::fs::write(src.join("b/ffmpeg"), ffmpeg).unwrap();
    std::fs::write(src.join("b/ffprobe"), "probe").unwrap();
    extra(&src);
    let tar = dir.join("a.tar");
    assert!(Command::new("tar").arg("-cf").arg(&tar).arg("-C").arg(&src).arg("b").status().unwrap().success());
    let bytes = std::fs::read(tar).unwrap();
    std::fs::remove_dir_all(src).unwrap();
    bytes
}

fn leak(s: String) -> &'static str {
    s.leak()
}

fn hash(b: &[u8]) -> &'static str {
    leak(sha256_hex(b).unwrap())
}

/// A store offering builds `one` and `two`, both described by `archive` holding `ffmpeg`.
fn store(dir: &Path, archive: &[u8], ffmpeg: &str) -> Store {
    let build = |id| Build {
        id,
        name: id,
        licence: "GPL v3",
        contents: "",
        parts: vec![Part { url: URL, size: archive.len() as u64, sha256: hash(archive) }].leak(),
        programs: vec![
            Program { name: "ffmpeg", part: 0, member: "b/ffmpeg", size: ffmpeg.len() as u64, sha256: hash(ffmpeg.as_bytes()) },
            Program { name: "ffprobe", part: 0, member: "b/ffprobe", size: 5, sha256: hash(b"probe") },
        ]
        .leak(),
    };
    Store { base: dir.join("data"), app: "app", builds: vec![build("one"), build("two")].leak() }
}

fn install(s: &Store, i: usize, bytes: &[u8]) -> Result<(), String> {
    s.install(&s.builds[i], &Fake(bytes.to_vec(), URL), &AtomicBool::new(false), &|_| {})
}

fn nothing_left(s: &Store) {
    assert!(s.installed().is_none());
    assert!(!s.root().join("one").exists() && !s.root().join("one.tmp").exists());
}

#[test]
fn an_install_is_private_selected_and_verified_before_use() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("ok");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    assert!(s.open().unwrap().is_none(), "nothing is used before the user installs one");
    install(&s, 0, &a).unwrap();
    assert_eq!(s.installed().unwrap().id, "one");
    let active = s.open().unwrap().unwrap();
    let p = active.program("ffmpeg").unwrap().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), GOOD.as_bytes());
    assert_eq!(std::fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(active.program("parec").unwrap(), None);
    let left: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 2, "no archive stays behind: {left:?}");
}

#[test]
fn a_wrong_archive_or_program_hash_keeps_what_was_there() {
    let d = scratch("hash");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    let mut bad = a.clone();
    bad[600] ^= 1;
    let e = install(&s, 0, &bad).unwrap_err();
    assert!(e.contains("SHA-256"), "{e}");
    nothing_left(&s);
    // the archive is the pinned one but the program in it is not
    let other = store(&d, &a, "#!/bin/sh\necho ' A..... aac'\necho ' V..... libx265'\n");
    let e = install(&other, 0, &a).unwrap_err();
    assert!(e.contains("ffmpeg"), "{e}");
    nothing_left(&other);
    install(&s, 0, &a).unwrap();
    assert!(install(&s, 1, &bad).is_err());
    assert_eq!(s.installed().unwrap().id, "one");
    assert!(s.open().unwrap().is_some());
}

#[test]
fn a_redirect_to_a_foreign_host_and_a_cancel_are_refused() {
    let d = scratch("host");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    let fake = Fake(a.clone(), "https://evil.example/a.tar");
    assert!(s.install(&s.builds[0], &fake, &AtomicBool::new(false), &|_| {}).unwrap_err().contains("host"));
    nothing_left(&s);
    assert!(s.install(&s.builds[0], &Fake(a, URL), &AtomicBool::new(true), &|_| {}).is_err());
    nothing_left(&s);
}

#[test]
fn links_and_paths_in_an_archive_reach_nothing() {
    let d = scratch("evil");
    let victim = d.join("victim");
    std::fs::write(&victim, GOOD).unwrap();
    // the program is a link to a file with the right content
    let linked = tar_of(&d, GOOD, &|src| {
        std::fs::remove_file(src.join("b/ffmpeg")).unwrap();
        std::os::unix::fs::symlink(&victim, src.join("b/ffmpeg")).unwrap();
    });
    let s = store(&d, &linked, GOOD);
    assert!(install(&s, 0, &linked).is_err());
    nothing_left(&s);
    // members with a climbing name are never written
    let src = d.join("climb");
    std::fs::create_dir_all(src.join("in/b")).unwrap();
    std::fs::write(src.join("evil"), "evil").unwrap();
    std::fs::write(src.join("in/b/ffmpeg"), GOOD).unwrap();
    std::fs::write(src.join("in/b/ffprobe"), "probe").unwrap();
    let tar = d.join("climb.tar");
    assert!(Command::new("tar").current_dir(src.join("in")).args(["-cPf"]).arg(&tar).args(["b", "../evil"]).status().unwrap().success());
    let bytes = std::fs::read(tar).unwrap();
    let s = store(&d, &bytes, GOOD);
    install(&s, 0, &bytes).unwrap();
    assert!(!s.root().join("evil").exists() && !s.base.join("app/evil").exists());
}

#[test]
fn an_ffmpeg_without_the_needed_encoders_is_not_selected() {
    let d = scratch("probe");
    let script = "#!/bin/sh\nexit 1\n";
    let a = tar_of(&d, script, &|_| {});
    let s = store(&d, &a, script);
    assert!(install(&s, 0, &a).unwrap_err().contains("new ffmpeg"));
    nothing_left(&s);
}

#[test]
fn a_change_after_the_install_is_reported_and_not_run() {
    let d = scratch("tamper");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    install(&s, 0, &a).unwrap();
    let active = s.open().unwrap().unwrap();
    let dir = s.root().join("one");
    std::fs::write(dir.join("version.dll"), "evil").unwrap();
    active.program("ffmpeg").unwrap();
    assert!(!dir.join("version.dll").exists());
    std::fs::write(dir.join("ffmpeg"), "evil").unwrap();
    assert!(active.program("ffmpeg").unwrap_err().contains("changed"));
    assert!(s.open().unwrap_err().contains("changed"));
    // a link to a good copy is not followed either
    std::fs::write(d.join("copy"), GOOD).unwrap();
    std::fs::remove_file(dir.join("ffmpeg")).unwrap();
    std::os::unix::fs::symlink(d.join("copy"), dir.join("ffmpeg")).unwrap();
    assert!(s.open().is_err());
}

#[test]
fn a_linked_builds_folder_is_refused() {
    let d = scratch("linked");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    std::fs::create_dir_all(d.join("elsewhere")).unwrap();
    std::fs::create_dir_all(s.base.join("app")).unwrap();
    std::os::unix::fs::symlink(d.join("elsewhere"), s.root()).unwrap();
    assert!(install(&s, 0, &a).is_err());
    assert_eq!(std::fs::read_dir(d.join("elsewhere")).unwrap().count(), 0);
}

#[test]
fn remove_deselects_and_deletes_and_a_new_choice_replaces_the_old() {
    let d = scratch("remove");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    install(&s, 0, &a).unwrap();
    install(&s, 1, &a).unwrap();
    assert_eq!(s.open().unwrap().unwrap().id, "two");
    assert!(!s.root().join("one").exists());
    s.remove().unwrap();
    assert!(s.installed().is_none() && s.open().unwrap().is_none() && !s.root().join("two").exists());
    s.remove().unwrap();
}

#[test]
fn every_pin_in_every_table_is_fixed_https_on_a_known_host() {
    let src = include_str!("ffmpeg_builds.rs");
    let pins = src.split("// ---- the pins").nth(1).unwrap();
    let values = |key: &str| pins.split(&format!("{key}: \"")).skip(1).map(|s| s.split('"').next().unwrap()).collect::<Vec<_>>();
    let urls = values("url");
    assert_eq!(urls.len(), 7);
    for u in urls {
        assert!(host_allowed(u, HOSTS) && !u.contains("latest"), "{u}");
        assert!(u.contains("autobuild-2026-11-30-") || u.contains("-9.1-") || u.contains("_9.1/"), "{u}");
    }
    assert!(values("sha256").iter().all(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))));
    assert!(values("member").iter().all(|m| !m.starts_with(['/', '-']) && !m.contains("..")));
    for b in BUILDS {
        assert_eq!(b.programs.iter().map(|p| p.name).collect::<Vec<_>>(), ["ffmpeg", "ffprobe"], "{}", b.id);
        assert!(b.parts.iter().all(|p| p.size <= MAX_ARCHIVE) && !b.host().is_empty());
    }
}

#[test]
fn the_download_allows_exactly_the_build_hosts() {
    let mut d = downloader();
    d.program = "/nonexistent/curl".into();
    let dest = scratch("dl").join("a");
    let fetch = |url| d.fetch(url, 10, &dest, &AtomicBool::new(false), &|_| {});
    assert!(matches!(fetch("https://github.com/x"), Err(UpdateError::Network(_))));
    assert!(matches!(fetch("https://evil.example/x"), Err(UpdateError::BadHost(_))));
    // no build comes from gyan.dev any more (its GPL source cannot be assembled)
    assert!(matches!(fetch("https://www.gyan.dev/x"), Err(UpdateError::BadHost(_))));
    assert!(matches!(fetch("http://github.com/x"), Err(UpdateError::BadHost(_))));
}

/// A download during which something else drops a file beside what is being installed.
struct Planting(Vec<u8>);

impl Downloader for Planting {
    fn fetch(&self, url: &str, size: u64, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError> {
        std::fs::write(dest.with_file_name("version.dll"), "evil").unwrap();
        Fake(self.0.clone(), URL).fetch(url, size, dest, cancel, progress)
    }
}

#[test]
fn nothing_planted_in_the_work_folder_is_beside_the_new_ffmpeg_when_it_first_runs() {
    let d = scratch("planted");
    let script = "#!/bin/sh\n[ -e \"${0%/*}/version.dll\" ] && exit 1\necho ' A..... aac'\necho ' V..... libx264'\n";
    let a = tar_of(&d, script, &|_| {});
    let s = store(&d, &a, script);
    s.install(&s.builds[0], &Planting(a), &AtomicBool::new(false), &|_| {}).unwrap();
    assert!(!s.root().join("one/version.dll").exists());
}

#[test]
fn the_build_in_use_is_not_downloaded_over() {
    let d = scratch("inuse");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    install(&s, 0, &a).unwrap();
    // holds no program, so no other test is handed this folder's files
    *CURRENT.lock().unwrap() = Some(Ok(Some(Active { id: "one", dir: s.root().join("one"), held: Vec::new() })));
    let again = install(&s, 0, &a);
    let other = install(&s, 1, &a);
    release();
    assert!(again.unwrap_err().contains("in use"));
    other.unwrap();
    assert!(s.root().join("one/ffmpeg").exists());
}

#[test]
fn remove_deletes_leftover_work_folders() {
    let d = scratch("leftover");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    std::fs::create_dir_all(s.root().join("two.tmp")).unwrap();
    std::fs::write(s.root().join("two.tmp/archive0.part"), "half").unwrap();
    s.remove().unwrap();
    assert!(!s.root().join("two.tmp").exists());
}

#[test]
fn remove_deletes_nothing_behind_a_linked_folder() {
    let d = scratch("linkedremove");
    let a = tar_of(&d, GOOD, &|_| {});
    let s = store(&d, &a, GOOD);
    let elsewhere = d.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("ffmpeg/one")).unwrap();
    std::fs::write(elsewhere.join("ffmpeg/active"), "one").unwrap();
    std::fs::create_dir_all(&s.base).unwrap();
    std::os::unix::fs::symlink(&elsewhere, s.base.join("app")).unwrap();
    assert!(s.remove().is_err());
    assert!(elsewhere.join("ffmpeg/active").exists() && elsewhere.join("ffmpeg/one").exists());
}

#[test]
fn a_probe_that_hangs_ends_at_its_deadline_or_on_cancel() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("hang");
    let p = d.join("ffmpeg");
    std::fs::write(&p, "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
    let start = std::time::Instant::now();
    let e = probe(&p, &AtomicBool::new(false), Duration::from_millis(200)).unwrap_err();
    assert!(e.contains("did not answer"), "{e}");
    let e = probe(&p, &AtomicBool::new(true), Duration::from_secs(60)).unwrap_err();
    assert!(e.contains("cancelled"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[cfg(target_os = "linux")]
#[test]
fn tar_takes_the_archive_as_a_local_file_and_finds_xz_only_in_the_system_folders() {
    let c = tar_command(Path::new("host:a.tar.xz"), "b/ffmpeg");
    assert!(c.get_args().any(|a| a == "--force-local"));
    assert!(c.get_envs().any(|(k, v)| k == "PATH" && v == Some("/usr/bin:/bin".as_ref())));
}
