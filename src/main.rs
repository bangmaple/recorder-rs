use slint::SharedString;
use std::cell::RefCell;
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;

slint::include_modules!();

fn stamp() -> String {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    s.to_string()
}

// shortcut: dshow mic name is hardcoded default, replace with device enumeration when mic selection is needed
fn video_input(mode: i32, title: &str, fps: i32) -> Vec<String> {
    let mut a = vec!["-f".into(), "gdigrab".into(), "-framerate".into(), fps.to_string()];
    a.push("-i".into());
    a.push(if mode == 1 { format!("title={title}") } else { "desktop".into() });
    a
}

fn start_record(ui: &App) -> Result<(Child, String), String> {
    let dir = ui.get_out_dir().to_string();
    let dir = if dir.is_empty() { ".".into() } else { dir };
    let mode = ui.get_mode();
    let title = ui.get_window_title().to_string();
    if mode == 1 && title.is_empty() {
        return Err("Enter a window title".into());
    }
    let mut args: Vec<String> = vec!["-y".into()];
    let ext = if mode == 2 { "mp3" } else { "mp4" };
    if mode != 2 {
        args.extend(video_input(mode, &title, ui.get_fps()));
    }
    if ui.get_mic() || mode == 2 {
        args.extend(["-f".into(), "dshow".into(), "-i".into(), "audio=default".into()]);
    }
    if mode != 2 {
        args.extend(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"].map(String::from));
    }
    let path = format!("{dir}/rec_{}.{ext}", stamp());
    args.push(path.clone());
    let child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    Ok((child, path))
}

fn stop_record(mut child: Child) {
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(b"q");
    }
    let _ = child.wait();
}

fn main() -> Result<(), slint::PlatformError> {
    let ui = App::new()?;
    let proc: Rc<RefCell<Option<Child>>> = Rc::new(RefCell::new(None));

    {
        let weak = ui.as_weak();
        let proc = proc.clone();
        ui.on_toggle_record(move || {
            let ui = weak.unwrap();
            if let Some(c) = proc.borrow_mut().take() {
                stop_record(c);
                ui.set_recording(false);
                ui.set_status("Saved".into());
                return;
            }
            match start_record(&ui) {
                Ok((c, p)) => {
                    *proc.borrow_mut() = Some(c);
                    ui.set_recording(true);
                    ui.set_status(SharedString::from(format!("Recording → {p}")));
                }
                Err(e) => ui.set_status(e.into()),
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_screenshot(move || {
            let ui = weak.unwrap();
            let dir = ui.get_out_dir().to_string();
            let dir = if dir.is_empty() { ".".into() } else { dir };
            let path = format!("{dir}/shot_{}.png", stamp());
            let mut args = vec!["-y".to_string()];
            args.extend(video_input(ui.get_mode(), &ui.get_window_title(), 1));
            args.extend(["-frames:v".into(), "1".into(), path.clone()]);
            let ok = Command::new("ffmpeg")
                .args(&args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            ui.set_status(if ok { format!("Saved {path}") } else { "Screenshot failed".into() }.into());
        });
    }

    ui.run()?;
    if let Some(c) = proc.borrow_mut().take() {
        stop_record(c);
    }
    Ok(())
}
