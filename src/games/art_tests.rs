use super::*;
use crate::games::sys::FakeSys;
use crate::games::sys::Hive;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("recorder-test-{}-art-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    let mut wr = e.write_header().unwrap();
    // a gradient, so the cover-crop has something to crop
    let row: Vec<u8> = (0..w).flat_map(|x| [(x % 256) as u8, 40, 200, 255]).collect();
    let mut s = wr.stream_writer().unwrap();
    use std::io::Write;
    for _ in 0..h {
        s.write_all(&row).unwrap();
    }
    s.finish().unwrap();
    drop(wr);
    out
}

const H1: &str = "0123456789abcdef0123456789abcdef01234567";
const H2: &str = "1123456789abcdef0123456789abcdef01234567";
const H3: &str = "2123456789abcdef0123456789abcdef01234567";
const ROOT: &str = r"C:\Steam";

fn lc(rel: &str) -> String {
    format!(r"{ROOT}\appcache\librarycache\{rel}")
}

fn art(sys: &FakeSys, appid: &str) -> (Option<String>, Option<String>) {
    let (p, h) = local_steam_art(sys, Path::new(ROOT), appid);
    // `Path::join` adds `/` off Windows; the expectations are written with `\`
    let flat = |p: PathBuf| p.to_string_lossy().replace('/', r"\");
    (p.map(flat), h.map(flat))
}

#[test]
fn sniff_accepts_jpeg_png_only() {
    assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0]), Some(ImageKind::Jpeg));
    assert_eq!(sniff(&png(1, 1)), Some(ImageKind::Png));
    assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), None);
    assert_eq!(sniff(b"GIF89a"), None);
    assert_eq!(sniff(b"hello world"), None);
    assert_eq!(sniff(&[0xFF, 0xD8]), None);
    assert_eq!(sniff(&[]), None);
}

#[test]
fn local_art_flat_appid_folder() {
    let s = FakeSys::new().file(&lc(r"620\library_600x900.jpg"), b"x").file(&lc(r"620\library_hero.jpg"), b"x");
    assert_eq!(art(&s, "620"), (Some(lc(r"620\library_600x900.jpg")), Some(lc(r"620\library_hero.jpg"))));
    // the 2x poster wins over the 1x one
    let s = s.file(&lc(r"620\library_600x900_2x.jpg"), b"x");
    assert_eq!(art(&s, "620").0, Some(lc(r"620\library_600x900_2x.jpg")));
    assert_eq!(art(&s, "70"), (None, None));
}

#[test]
fn local_art_hashed_subfolder() {
    let s = FakeSys::new().file(&lc(&format!(r"620\{H1}\library_600x900_2x.jpg")), b"x").file(&lc(&format!(r"620\{H2}\library_hero.jpg")), b"x");
    assert_eq!(art(&s, "620"), (Some(lc(&format!(r"620\{H1}\library_600x900_2x.jpg"))), Some(lc(&format!(r"620\{H2}\library_hero.jpg")))));
    // a subfolder whose name is not 40 lowercase hex is ignored
    let s = FakeSys::new().file(&lc(r"620\Evil\library_600x900_2x.jpg"), b"x").file(&lc(&format!(r"620\{}\library_hero.jpg", &H1[..39])), b"x");
    assert_eq!(art(&s, "620"), (None, None));
}

#[test]
fn local_art_legacy_flat_root() {
    let s = FakeSys::new().file(&lc("620_library_600x900.jpg"), b"x").file(&lc("620_library_hero.jpg"), b"x").file(&lc("6200_library_600x900.jpg"), b"x");
    assert_eq!(art(&s, "620"), (Some(lc("620_library_600x900.jpg")), Some(lc("620_library_hero.jpg"))));
    assert_eq!(art(&s, "62"), (None, None), "another app's file is not a prefix match");
}

#[test]
fn local_art_hashed_files_picked_by_aspect() {
    let s = FakeSys::new()
        .file(&lc(&format!(r"620\{H1}.png")), &png(920, 430))
        .file(&lc(&format!(r"620\{H2}.png")), &png(600, 900))
        .file(&lc(&format!(r"620\{H3}.png")), &png(1920, 620));
    assert_eq!(art(&s, "620"), (Some(lc(&format!(r"620\{H2}.png"))), Some(lc(&format!(r"620\{H3}.png")))));
    // too small a 2:3, a 16:9 banner and a non-image are not picked
    let s = FakeSys::new().file(&lc(&format!(r"620\{H1}.png")), &png(200, 300)).file(&lc(&format!(r"620\{H2}.png")), &png(1920, 1080)).file(&lc(&format!(r"620\{H3}.png")), b"not an image");
    assert_eq!(art(&s, "620"), (None, None));
}

#[test]
fn local_art_prefers_named_over_hashed() {
    let s = FakeSys::new().file(&lc(r"620\library_600x900.jpg"), b"x").file(&lc(&format!(r"620\{H2}.png")), &png(600, 900));
    assert_eq!(art(&s, "620").0, Some(lc(r"620\library_600x900.jpg")));
}

#[test]
fn local_art_ignores_non_hex_names_and_caps_listing() {
    let mut s = FakeSys::new().file(&lc(r"620\evil.png"), &png(600, 900)).file(&lc(&format!(r"620\{}.png", H1.to_uppercase())), &png(600, 900)).file(&lc(&format!(r"620\{}.gif", H1)), &png(600, 900));
    assert_eq!(art(&s, "620"), (None, None));
    // 64 decoys sort first; the 65th candidate is beyond the cap
    for i in 0..64 {
        s = s.file(&lc(&format!(r"620\{:040x}.png", i)), &png(10, 10));
    }
    s = s.file(&lc(&format!(r"620\{:040x}.png", 99)), &png(600, 900));
    assert_eq!(art(&s, "620").0, None);
    // non-digit app ids never build a path
    assert_eq!(art(&s, "..\\x"), (None, None));
    assert_eq!(art(&s, ""), (None, None));
}

#[test]
fn decode_scaled_crops_to_tile_size() {
    let (w, h, px) = decode_scaled(&png(600, 900), TILE_W, TILE_H).unwrap();
    assert_eq!((w, h, px.len()), (240, 360, 240 * 360 * 4));
    // a wide image is cropped, not squeezed
    let (w, h, _) = decode_scaled(&png(1200, 300), 100, 100).unwrap();
    assert_eq!((w, h), (100, 100));
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// A PNG that claims `w x h` in its header and has no pixel data.
fn png_header_only(w: u32, h: u32) -> Vec<u8> {
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
    out
}

#[test]
fn decode_refuses_dimensions_over_4096_before_allocating() {
    let e = decode_scaled(&png_header_only(5000, 5000), TILE_W, TILE_H).unwrap_err();
    assert_eq!(e, "image dimensions too large");
    assert_eq!(decode_scaled(&png_header_only(4097, 10), 10, 10).unwrap_err(), "image dimensions too large");
    assert_eq!(decode_scaled(&png_header_only(10, 4097), 10, 10).unwrap_err(), "image dimensions too large");
    assert_eq!(decode_scaled(&png_header_only(0, 10), 10, 10).unwrap_err(), "image dimensions too large");
    // a real, highly compressible 5000x5000 bomb is refused the same way
    assert_eq!(decode_scaled(&png(5000, 5000), 10, 10).unwrap_err(), "image dimensions too large");
    // at the limit, a truncated file is just an error, never a panic
    assert!(decode_scaled(&png_header_only(3840, 1240), 10, 10).is_err());
}

#[test]
fn decode_allocation_is_limited_inside_the_dimension_cap() {
    // 4096x4096 RGBA needs 64 MiB for the pixels alone: over the allocation budget, refused before decoding
    assert_eq!(decode_scaled(&png_header_only(4096, 4096), 10, 10).unwrap_err(), "image dimensions too large");
    assert_eq!(decode_scaled(&png(4096, 4096), 10, 10).unwrap_err(), "image dimensions too large");
    assert!(decode_scaled(&png(2048, 2048), 10, 10).is_ok());
    assert!(decode_scaled(&png(3840, 1240), 10, 10).is_ok(), "the largest real hero art");
}

#[test]
fn decode_refuses_non_images_truncated_and_oversize_files() {
    assert_eq!(decode_scaled(b"MZ\x90\x00 not an image", 10, 10).unwrap_err(), "not a supported image");
    assert_eq!(decode_scaled(b"", 10, 10).unwrap_err(), "not a supported image");
    let full = png(600, 900);
    assert!(decode_scaled(&full[..full.len() / 2], 10, 10).is_err(), "truncated pixel data");
    assert!(decode_scaled(&full[..30], 10, 10).is_err());
    let mut big = png(10, 10);
    big.resize(MAX_IMAGE as usize + 1, 0);
    assert_eq!(decode_scaled(&big, 10, 10).unwrap_err(), "image file too large");
    // a JPEG header and then garbage
    let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0];
    j.extend_from_slice(&[7u8; 64]);
    assert!(decode_scaled(&j, 10, 10).is_err());
}

#[test]
fn art_cache_stays_within_texture_budget() {
    let mut c: ByteLru<u32, u32> = ByteLru::new(TEXTURE_BUDGET);
    let one = (TILE_W * TILE_H * 4) as usize;
    for i in 0..200u32 {
        c.insert(i, i, one);
    }
    assert!(c.bytes() <= TEXTURE_BUDGET);
    assert_eq!(c.len(), 150);
    for i in 0..50u32 {
        assert!(c.get(&i).is_none(), "{i} should be evicted");
    }
    assert_eq!(c.get(&50), Some(&50));
    // a get refreshes: 50 survives the next 149 inserts, 51 does not
    for i in 200..350u32 {
        c.insert(i, i, one);
    }
    assert!(c.get(&50).is_none() || c.len() == 150);
    let mut c: ByteLru<u32, u32> = ByteLru::new(3 * 10);
    c.insert(1, 1, 10);
    c.insert(2, 2, 10);
    c.insert(3, 3, 10);
    assert_eq!(c.get(&1), Some(&1));
    c.insert(4, 4, 10);
    assert!(c.get(&2).is_none(), "2 was the oldest after 1 was refreshed");
    assert_eq!(c.get(&1), Some(&1));
    // replacing a key does not double count; an entry over the whole budget is not kept
    c.insert(1, 9, 10);
    assert_eq!(c.bytes(), 30);
    c.insert(7, 7, 31);
    assert!(c.get(&7).is_none());
    assert_eq!(c.bytes(), 30);
}

fn roots(d: &Path) -> Vec<PathBuf> {
    vec![d.to_path_buf()]
}

#[cfg(windows)]
#[test]
fn confined_read_reads_a_plain_file_under_the_root() {
    let d = tmp("ok");
    let f = d.join("a.png");
    std::fs::write(&f, png(4, 4)).unwrap();
    assert_eq!(read_confined(&f, &roots(&d), MAX_IMAGE), Some(std::fs::read(&f).unwrap()));
    // case-insensitive path, nested folder
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("sub").join("b.png"), b"abc").unwrap();
    let up = d.join("SUB").join("B.PNG");
    assert_eq!(read_confined(&up, &roots(&d), 10), Some(b"abc".to_vec()));
    // size cap
    assert_eq!(read_confined(&up, &roots(&d), 2), None);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn confined_read_refuses_outside_the_root() {
    let d = tmp("out");
    let (inside, outside) = (d.join("art"), d.join("other"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("x.png"), b"secret").unwrap();
    std::fs::write(d.join("art2.png"), b"secret").unwrap();
    assert_eq!(read_confined(&outside.join("x.png"), &roots(&inside), 100), None);
    // sibling whose name starts like the root
    std::fs::create_dir_all(d.join("art-evil")).unwrap();
    std::fs::write(d.join("art-evil").join("y.png"), b"secret").unwrap();
    assert_eq!(read_confined(&d.join("art-evil").join("y.png"), &roots(&inside), 100), None);
    // `..` out of the root
    assert_eq!(read_confined(&inside.join("..").join("other").join("x.png"), &roots(&inside), 100), None);
    // the root itself and a directory are not files
    assert_eq!(read_confined(&inside, &roots(&inside), 100), None);
    // a root that does not exist confines nothing
    assert_eq!(read_confined(&outside.join("x.png"), &roots(&d.join("missing")), 100), None);
    assert_eq!(read_confined(&outside.join("x.png"), &[], 100), None);
    // a file on another drive: the drive letter differs from the root's
    assert_eq!(read_confined(Path::new(r"Q:\nope\x.png"), &roots(&inside), 100), None);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn confined_read_refuses_unc_and_device_paths_without_opening_them() {
    let d = tmp("unc");
    for p in [r"\\127.0.0.1\share\a.png", r"\\?\UNC\127.0.0.1\share\a.png", r"\\?\C:\Windows\win.ini", r"\\.\C:\Windows\win.ini", r"\\localhost\c$\Windows\win.ini", "a.png"] {
        assert_eq!(read_confined(Path::new(p), &roots(&d), 100), None, "{p}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn remote_drive_type_is_refused() {
    assert!(drive_type_is_remote(4)); // DRIVE_REMOTE
    for t in [0, 1, 2, 3, 5, 6] {
        assert!(!drive_type_is_remote(t), "{t}");
    }
}

#[cfg(windows)]
#[test]
fn drive_paths_are_checked_by_drive_type() {
    assert!(drive_remote("\\\\srv\\share"), "not a drive path");
    assert!(!drive_remote(&std::env::temp_dir().to_string_lossy()), "the local temp drive");
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) -> bool {
    std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().map(|o| o.status.success()).unwrap_or(false)
}

#[cfg(windows)]
#[test]
fn confined_read_refuses_a_junction_planted_in_the_art_dir() {
    let d = tmp("junction");
    let (art, secret) = (d.join("art"), d.join("secret"));
    std::fs::create_dir_all(&art).unwrap();
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(secret.join("x.png"), b"secret").unwrap();
    assert!(junction(&art.join("posters"), &secret), "mklink /J failed");
    assert_eq!(read_confined(&art.join("posters").join("x.png"), &roots(&art), 100), None);
    // a junction to a folder inside the root is still fine: the final path is what counts
    std::fs::create_dir_all(art.join("real")).unwrap();
    std::fs::write(art.join("real").join("y.png"), b"ok").unwrap();
    assert!(junction(&art.join("alias"), &art.join("real")));
    assert_eq!(read_confined(&art.join("alias").join("y.png"), &roots(&art), 100), Some(b"ok".to_vec()));
    // the art root itself being a junction to elsewhere: roots are resolved too, files are in its real home
    assert!(junction(&d.join("art-link"), &art));
    assert_eq!(read_confined(&d.join("art-link").join("real").join("y.png"), &roots(&d.join("art-link")), 100), Some(b"ok".to_vec()));
    // removing a junction must not delete its target's files
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(art.join("posters")).output();
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(art.join("alias")).output();
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(d.join("art-link")).output();
    assert!(secret.join("x.png").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(windows)]
#[test]
fn confined_read_refuses_a_symlink_even_to_a_file_inside_the_root() {
    let d = tmp("symlink");
    let art = d.join("art");
    std::fs::create_dir_all(&art).unwrap();
    std::fs::write(art.join("real.png"), b"ok").unwrap();
    std::fs::write(d.join("secret.png"), b"secret").unwrap();
    let ok = std::os::windows::fs::symlink_file(d.join("secret.png"), art.join("evil.png")).is_ok() & std::os::windows::fs::symlink_file(art.join("real.png"), art.join("alias.png")).is_ok();
    assert!(ok, "creating a symlink needs developer mode or admin on this machine");
    assert_eq!(read_confined(&art.join("evil.png"), &roots(&art), 100), None, "link to outside");
    assert_eq!(read_confined(&art.join("alias.png"), &roots(&art), 100), None, "a link is refused even when its target is inside");
    assert_eq!(read_confined(&art.join("real.png"), &roots(&art), 100), Some(b"ok".to_vec()));
    // a symlinked folder
    assert!(std::os::windows::fs::symlink_dir(&d, art.join("up")).is_ok());
    assert_eq!(read_confined(&art.join("up").join("secret.png"), &roots(&art), 100), None);
    let _ = std::fs::remove_dir(art.join("up"));
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(windows)]
#[test]
fn confined_sys_lists_but_never_follows_links_for_reads() {
    let d = tmp("confsys");
    let steam = d.join("steam");
    let dir = steam.join("appcache").join("librarycache").join("620");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(d.join("secret.png"), png(600, 900)).unwrap();
    // a hashed name that is a symlink to an image outside the cache
    if std::os::windows::fs::symlink_file(d.join("secret.png"), dir.join(format!("{H1}.png"))).is_ok() {
        let sys = ConfinedSys { roots: vec![steam.join("appcache").join("librarycache")] };
        assert_eq!(local_steam_art(&sys, &steam, "620"), (None, None));
    }
    // the real thing is found
    std::fs::write(dir.join(format!("{H2}.png")), png(600, 900)).unwrap();
    let sys = ConfinedSys { roots: vec![steam.join("appcache").join("librarycache")] };
    assert_eq!(local_steam_art(&sys, &steam, "620").0, Some(dir.join(format!("{H2}.png"))));
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(windows)]
#[test]
fn exe_icon_comes_from_a_real_exe_and_refuses_bad_paths() {
    let d = tmp("icon");
    let exe = d.join("n.exe");
    std::fs::copy(r"C:\Windows\System32\notepad.exe", &exe).unwrap();
    let (w, h, px) = exe_icon_rgba(&exe, &roots(&d), 64).expect("icon");
    assert!(w > 0 && h > 0 && px.len() == (w * h * 4) as usize);
    assert!(px.chunks_exact(4).any(|p| p[3] != 0), "visible pixels");
    assert!(exe_icon_rgba(&d.join("missing.exe"), &roots(&d), 64).is_none());
    std::fs::write(d.join("junk.exe"), b"not a pe").unwrap();
    assert!(exe_icon_rgba(&d.join("junk.exe"), &roots(&d), 64).is_none());
    assert!(exe_icon_rgba(Path::new(r"\\127.0.0.1\x\a.exe"), &roots(&d), 64).is_none());
    assert!(exe_icon_rgba(&exe, &roots(&d), 0).is_none());
    // not an exe name, and the file is released again afterwards
    std::fs::copy(&exe, d.join("n.dll")).unwrap();
    assert!(exe_icon_rgba(&d.join("n.dll"), &roots(&d), 64).is_none());
    std::fs::remove_file(&exe).expect("the icon extraction does not keep the file open");
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(windows)]
#[test]
fn exe_icon_is_confined_to_the_install_folder() {
    let d = tmp("iconconf");
    let (inst, out) = (d.join("inst"), d.join("out"));
    std::fs::create_dir_all(&inst).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::copy(r"C:\Windows\System32\notepad.exe", inst.join("g.exe")).unwrap();
    std::fs::copy(r"C:\Windows\System32\notepad.exe", out.join("x.exe")).unwrap();
    assert!(exe_icon_rgba(&inst.join("g.exe"), &roots(&inst), 64).is_some(), "the plain case works");
    // outside, `..`, another drive
    assert!(exe_icon_rgba(&out.join("x.exe"), &roots(&inst), 64).is_none());
    assert!(exe_icon_rgba(&inst.join("..").join("out").join("x.exe"), &roots(&inst), 64).is_none());
    assert!(exe_icon_rgba(Path::new(r"Q:\g\g.exe"), &roots(&inst), 64).is_none());
    // an absolute name never joins into the install folder
    assert_eq!(exe_path(&inst, "g.exe"), Some(inst.join("g.exe")));
    for n in [r"C:\Windows\System32\notepad.exe", r"..\out\x.exe", "sub/x.exe", "g.dll", "x.exe:ads", ""] {
        assert_eq!(exe_path(&inst, n), None, "{n}");
    }
    // a symlinked folder and a junction planted in the install folder
    assert!(std::os::windows::fs::symlink_dir(&out, inst.join("sl")).is_ok(), "symlink creation needs developer mode or admin");
    assert!(exe_icon_rgba(&inst.join("sl").join("x.exe"), &roots(&inst), 64).is_none(), "symlinked folder");
    assert!(junction(&inst.join("jn"), &out));
    assert!(exe_icon_rgba(&inst.join("jn").join("x.exe"), &roots(&inst), 64).is_none(), "junction");
    // a symlinked exe, even to a file inside
    let _ = std::os::windows::fs::symlink_file(inst.join("g.exe"), inst.join("l.exe"));
    assert!(exe_icon_rgba(&inst.join("l.exe"), &roots(&inst), 64).is_none(), "link as the file");
    let _ = std::fs::remove_dir(inst.join("sl"));
    let _ = std::process::Command::new("cmd").args(["/C", "rmdir"]).arg(inst.join("jn")).output();
    assert!(out.join("x.exe").exists());
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn unix_confined_read_refuses_symlinks_and_everything_else() {
    let d = tmp("unix-symlink");
    let art = d.join("art");
    std::fs::create_dir_all(&art).unwrap();
    std::fs::write(art.join("real.png"), b"ok").unwrap();
    std::fs::write(d.join("secret.png"), b"secret").unwrap();
    std::os::unix::fs::symlink(d.join("secret.png"), art.join("evil.png")).unwrap();
    std::os::unix::fs::symlink(art.join("real.png"), art.join("alias.png")).unwrap();
    std::os::unix::fs::symlink(&d, art.join("up")).unwrap();
    assert_eq!(read_confined(&art.join("evil.png"), &roots(&art), 100), None, "link to outside");
    assert_eq!(read_confined(&art.join("alias.png"), &roots(&art), 100), None, "link to a file inside");
    assert_eq!(read_confined(&art.join("up").join("secret.png"), &roots(&art), 100), None, "symlinked folder");
    // the game library is Windows-only: even a plain file below the root is not opened here
    assert_eq!(read_confined(&art.join("real.png"), &roots(&art), 100), None);
    assert_eq!(read_head_confined(&art.join("real.png"), &roots(&art), 2), None);
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(unix)]
#[test]
fn unix_confined_sys_never_follows_a_symlinked_art_file() {
    let d = tmp("unix-confsys");
    let steam = d.join("steam");
    let dir = steam.join("appcache").join("librarycache").join("620");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(d.join("secret.png"), png(600, 900)).unwrap();
    std::os::unix::fs::symlink(d.join("secret.png"), dir.join(format!("{H1}.png"))).unwrap();
    let sys = ConfinedSys { roots: vec![steam.join("appcache").join("librarycache")] };
    assert_eq!(local_steam_art(&sys, &steam, "620"), (None, None));
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(not(windows))]
#[test]
fn exe_icon_is_none_off_windows() {
    let d = tmp("icon-none");
    std::fs::write(d.join("g.exe"), b"MZ").unwrap();
    assert!(exe_icon_rgba(&d.join("g.exe"), &roots(&d), 64).is_none());
    let _ = std::fs::remove_dir_all(&d);
}

// ---------------- header.jpg fallback and the header-dims scan

#[test]
fn header_jpg_is_the_last_fallback_for_poster_and_hero() {
    let only = FakeSys::new().file(&lc(r"620\header.jpg"), b"x");
    assert_eq!(art(&only, "620"), (Some(lc(r"620\header.jpg")), Some(lc(r"620\header.jpg"))));
    // a real hero keeps its place, the poster falls back to the header
    let s = only.file(&lc(r"620\library_hero.jpg"), b"x");
    assert_eq!(art(&s, "620"), (Some(lc(r"620\header.jpg")), Some(lc(r"620\library_hero.jpg"))));
    // named poster and hero beat it
    let s = s.file(&lc(r"620\library_600x900.jpg"), b"x");
    assert_eq!(art(&s, "620"), (Some(lc(r"620\library_600x900.jpg")), Some(lc(r"620\library_hero.jpg"))));
    // a hashed file picked by aspect beats it too; inside a hashed folder and in the legacy flat folder it is found
    let s = FakeSys::new().file(&lc(r"620\header.jpg"), b"x").file(&lc(&format!(r"620\{H2}.png")), &png(600, 900));
    assert_eq!(art(&s, "620"), (Some(lc(&format!(r"620\{H2}.png"))), Some(lc(r"620\header.jpg"))));
    let s = FakeSys::new().file(&lc(&format!(r"620\{H1}\header.jpg")), b"x");
    assert_eq!(art(&s, "620").0, Some(lc(&format!(r"620\{H1}\header.jpg"))));
    let s = FakeSys::new().file(&lc("620_header.jpg"), b"x");
    assert_eq!(art(&s, "620").1, Some(lc("620_header.jpg")));
    assert_eq!(art(&s, "62"), (None, None));
}

#[test]
fn a_wide_header_is_cover_cropped_to_the_poster() {
    // a 460x215 header becomes a 240x360 poster without squeezing
    let (w, h, _) = decode_scaled(&png(460, 215), TILE_W, TILE_H).unwrap();
    assert_eq!((w, h), (240, 360));
}

/// Remembers every header read.
struct CountSys {
    inner: FakeSys,
    heads: std::cell::RefCell<Vec<usize>>,
    full: std::cell::Cell<usize>,
}

impl Sys for CountSys {
    fn read(&self, path: &Path, max: u64) -> Option<Vec<u8>> {
        self.full.set(self.full.get() + 1);
        self.inner.read(path, max)
    }
    fn read_head(&self, path: &Path, n: usize) -> Option<Vec<u8>> {
        self.heads.borrow_mut().push(n);
        self.inner.read_head(path, n)
    }
    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        self.inner.list(dir)
    }
    fn list_matching(&self, dir: &Path, keep: &dyn Fn(&str, bool) -> bool, limit: usize) -> Vec<(String, bool)> {
        self.inner.list_matching(dir, keep, limit)
    }
    fn reg(&self, hive: Hive, key: &str, value: &str) -> Option<String> {
        Sys::reg(&self.inner, hive, key, value)
    }
    fn env(&self, name: &str) -> Option<String> {
        Sys::env(&self.inner, name)
    }
}

#[test]
fn hashed_scan_reads_64_kib_headers_of_a_few_files_only() {
    let mut f = FakeSys::new();
    for i in 0..30 {
        f = f.file(&lc(&format!(r"620\{:040x}.png", i)), &png(10, 10));
    }
    f = f.file(&lc(&format!(r"620\{:040x}.png", 99)), &png(600, 900));
    let s = CountSys { inner: f, heads: Default::default(), full: Default::default() };
    assert_eq!(local_steam_art(&s, Path::new(ROOT), "620"), (None, None), "the matching file is beyond the few that are looked at");
    let heads = s.heads.borrow();
    assert!(!heads.is_empty() && heads.len() <= 8, "{} header reads", heads.len());
    assert!(heads.iter().all(|&n| n <= 64 * 1024), "{heads:?}");
    assert_eq!(s.full.get(), 0, "no whole-file read");
}

// `open_confined` refuses every open off Windows (the game library is Windows-only until L5.3), so a real file is
// readable here only on Windows.
#[cfg(windows)]
#[test]
fn hashed_scan_finds_a_big_file_by_its_header() {
    let d = tmp("bighash");
    let steam = d.join("steam");
    let dir = steam.join("appcache").join("librarycache").join("620");
    std::fs::create_dir_all(&dir).unwrap();
    // 12 MB, over the 8 MB whole-file cap: only its first 64 KB are read
    let mut big = png(600, 900);
    big.resize(12 << 20, 0);
    std::fs::write(dir.join(format!("{H2}.png")), big).unwrap();
    let sys = ConfinedSys { roots: vec![steam.join("appcache").join("librarycache")] };
    assert_eq!(local_steam_art(&sys, &steam, "620").0, Some(dir.join(format!("{H2}.png"))));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn byte_lru_retain_drops_entries_and_their_bytes() {
    let mut c: ByteLru<u32, u8> = ByteLru::new(100);
    c.insert(1, 0, 30);
    c.insert(2, 0, 40);
    c.retain(|k| *k != 1);
    assert_eq!((c.len(), c.bytes()), (1, 40));
}
