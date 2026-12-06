//! The real `App` must construct on a 1 MiB stack (the Windows default main-thread reserve).
//! A stack overflow aborts the process, so the construction runs in a child (this binary, re-executed).
mod common;
use common::ui::install_platform;

slint::slint! {
    export { App } from "../ui/app.slint";
}

const CHILD: &str = "RECORDER_STACK_CHILD_KIB";

fn construct_on(stack: usize) {
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(|| {
            install_platform();
            let ui = App::new().expect("app");
            drop(ui);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Child entry: does nothing unless re-executed by `survives`.
#[test]
fn child_entry() {
    if let Ok(kib) = std::env::var(CHILD) {
        construct_on(kib.parse::<usize>().unwrap() * 1024);
    }
}

fn survives(kib: usize) -> bool {
    let st = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["child_entry", "--exact", "--test-threads=1", "--nocapture"])
        .env(CHILD, kib.to_string())
        .output()
        .unwrap();
    st.status.success()
}

#[cfg(windows)]
/// SizeOfStackReserve from the PE optional header (the main-thread stack the exe gets).
fn stack_reserve(exe: &str) -> usize {
    let b = std::fs::read(exe).unwrap();
    let pe = u32::from_le_bytes(b[0x3c..0x40].try_into().unwrap()) as usize;
    let opt = pe + 24;
    assert_eq!(&b[opt..opt + 2], &[0x0b, 0x02], "PE32+ expected");
    u64::from_le_bytes(b[opt + 72..opt + 80].try_into().unwrap()) as usize
}

/// The generated `App` is built by value on the stack (~360 KiB, copied several times), so the
/// exe must reserve a main-thread stack with headroom; `App::new` must survive on exactly that.
#[cfg(windows)]
#[test]
fn app_constructs_on_the_exe_main_stack() {
    let reserve = stack_reserve(env!("CARGO_BIN_EXE_recorder-rs"));
    assert!(reserve >= 8 << 20, "recorder-rs reserves only {reserve} bytes of main stack");
    assert!(survives(reserve / 1024), "App::new overflows the {reserve}-byte main stack");
}

/// Linux/macOS: the main thread's stack is the OS limit (ulimit -s, typically 8 MiB), not a PE reserve, so the
/// check is that `App::new` survives on a 16 MiB thread (the size the Windows exe reserves).
#[cfg(not(windows))]
#[test]
fn app_constructs_on_a_16_mib_stack() {
    assert!(survives(16 * 1024), "App::new overflows a 16 MiB stack");
}

/// `cargo test --test startup_stack -- --ignored --nocapture` prints the smallest stack that survives.
#[test]
#[ignore]
fn measure_stack_need() {
    for kib in [256, 512, 768, 1024, 1536, 2048, 4096, 8192, 16384] {
        eprintln!("{kib} KiB: {}", if survives(kib) { "ok" } else { "overflow" });
    }
}
