//! Where the app keeps its files. `resolve` is pure (std only) so every OS's rules are tested on every OS; the
//! facade functions feed it the real environment.
use std::path::PathBuf;
use std::sync::OnceLock;

const DEFAULT_APP: &str = "recorder-rs";
static APP_NAME: OnceLock<&'static str> = OnceLock::new();

/// The app folder name: `recorder-rs`, unless `set_app_name` chose another one before this was first read.
pub fn app_name() -> &'static str {
    APP_NAME.get_or_init(|| DEFAULT_APP)
}

/// Chooses the app folder name for this process (`recorder-gpui` for the GPUI binary). False, and no change,
/// once a name was already set or read.
pub fn set_app_name(name: &'static str) -> bool {
    APP_NAME.set(name).is_ok()
}

/// The folders (and so the socket or pipe, token file and settings) of the shipped app, `recorder-gpui`. Both it and
/// its bridge `recorder-mcp` call this before anything reads `app_name`, so that they meet; the cutover removes it.
pub fn use_gpui_app_name() {
    set_app_name("recorder-gpui");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    Macos,
}

impl Os {
    /// The OS this binary runs on (any non-Windows, non-macOS target follows the Linux/XDG rules).
    pub const HOST: Os = if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Macos
    } else {
        Os::Linux
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Config,
    Data,
    State,
    Runtime,
    Video,
}

/// Why there is no safe place for per-user state (tokens, the activity log): shown next to "Agent access is off:".
pub const NO_STATE_DIR: &str = if cfg!(windows) { "LOCALAPPDATA is not set" } else { "XDG_STATE_HOME and HOME are not set" };

/// A non-empty value; `absolute` also requires an absolute Unix path (the XDG spec ignores relative ones). Only the
/// Linux and macOS rules ask for it, so it does not depend on the host: `Path::is_absolute` on Windows rejects `/x`.
fn var(env: &dyn Fn(&str) -> Option<String>, k: &str, absolute: bool) -> Option<PathBuf> {
    let v = env(k).filter(|v| !v.is_empty())?;
    let p = PathBuf::from(v);
    (!absolute || p.as_os_str().as_encoded_bytes().starts_with(b"/")).then_some(p)
}

/// The directory for `kind` under `env` on `os` for the app named `app_name()`, or `None` when the variables it needs are missing or unusable.
/// `Config`, `Data`, `State` and `Runtime` end in the app name (the macOS `Runtime` in `rs`, for the socket path limit); `Video` is the user's videos folder itself.
pub fn resolve(os: Os, env: &dyn Fn(&str) -> Option<String>, kind: Dir) -> Option<PathBuf> {
    resolve_named(os, env, kind, app_name())
}

/// `resolve` for an explicit app folder `name`. The macOS `Runtime` folder is `rs` for the default name and `rsg` for any other.
pub fn resolve_named(os: Os, env: &dyn Fn(&str) -> Option<String>, kind: Dir, name: &str) -> Option<PathBuf> {
    match os {
        Os::Windows => match kind {
            Dir::Config => var(env, "APPDATA", false).map(|p| p.join(name)),
            Dir::Data | Dir::State => var(env, "LOCALAPPDATA", false).map(|p| p.join(name)),
            Dir::Runtime => None,
            Dir::Video => var(env, "USERPROFILE", false).map(|p| p.join("Videos")),
        },
        Os::Linux => {
            let home = || var(env, "HOME", true);
            let xdg = |k: &str, fallback: &[&str]| match var(env, k, true) {
                Some(p) => Some(p.join(name)),
                None => home().map(|h| fallback.iter().fold(h, |p, s| p.join(s)).join(name)),
            };
            match kind {
                Dir::Config => xdg("XDG_CONFIG_HOME", &[".config"]),
                Dir::Data => xdg("XDG_DATA_HOME", &[".local", "share"]),
                Dir::State => xdg("XDG_STATE_HOME", &[".local", "state"]),
                // no HOME fallback: a guessed location could be readable by other users
                Dir::Runtime => var(env, "XDG_RUNTIME_DIR", true).map(|p| p.join(name)),
                Dir::Video => home().map(|h| h.join("Videos")),
            }
        }
        Os::Macos => {
            // macOS has no XDG_RUNTIME_DIR; `$TMPDIR` is the per-user private /var/folders/../T (0700, ours; the user of the
            // directory checks that). The folder is `rs`, not `recorder-rs`: a unix socket path must fit in 104 bytes there.
            // No fallback to a shared /tmp.
            if kind == Dir::Runtime {
                let short = if name == DEFAULT_APP { "rs" } else { "rsg" };
                return var(env, "TMPDIR", true).map(|p| p.join(short));
            }
            let home = var(env, "HOME", true)?;
            match kind {
                Dir::Config | Dir::Data | Dir::State => Some(home.join("Library").join("Application Support").join(name)),
                Dir::Runtime => None, // handled above
                Dir::Video => Some(home.join("Movies")),
            }
        }
    }
}

/// Where lock files live on `os`: the default app's runtime dir (per login session and private), else its state dir.
/// Never follows `set_app_name`, so that all the apps meet on one file.
pub fn lock_dir_on(os: Os, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    resolve_named(os, env, Dir::Runtime, DEFAULT_APP).or_else(|| resolve_named(os, env, Dir::State, DEFAULT_APP))
}

/// `lock_dir_on` this host and its environment.
pub fn lock_dir() -> Option<PathBuf> {
    lock_dir_on(Os::HOST, &real_env)
}

fn real_env(k: &str) -> Option<String> {
    std::env::var_os(k).map(|v| v.to_string_lossy().into_owned())
}

/// Windows `%APPDATA%\recorder-rs`; Linux `$XDG_CONFIG_HOME/recorder-rs`.
pub fn config_dir() -> Option<PathBuf> {
    resolve(Os::HOST, &real_env, Dir::Config)
}

/// A file inside the config dir. With no config dir (the variables are unset) the app folder name stays as a relative
/// prefix, as the old Windows code did: `recorder-rs\settings.json`.
pub fn config_file(name: &str) -> PathBuf {
    config_file_with(Os::HOST, &real_env, name)
}

/// `config_file` with an injectable OS and environment (pure, so every OS's rule is tested on every OS).
pub fn config_file_with(os: Os, env: &dyn Fn(&str) -> Option<String>, name: &str) -> PathBuf {
    resolve(os, env, Dir::Config).unwrap_or_else(|| PathBuf::from(app_name())).join(name)
}

/// Windows `%LOCALAPPDATA%\recorder-rs`; Linux `$XDG_DATA_HOME/recorder-rs`.
pub fn data_dir() -> Option<PathBuf> {
    resolve(Os::HOST, &real_env, Dir::Data)
}

/// Windows: the data dir; Linux `$XDG_STATE_HOME/recorder-rs`. See `NO_STATE_DIR` for the `None` case.
pub fn state_dir() -> Option<PathBuf> {
    resolve(Os::HOST, &real_env, Dir::State)
}

/// Linux `$XDG_RUNTIME_DIR/recorder-rs`, macOS `$TMPDIR/rs` (ownership and mode are checked by the user of the directory); Windows `None`.
pub fn runtime_dir() -> Option<PathBuf> {
    resolve(Os::HOST, &real_env, Dir::Runtime)
}

/// The default output folder. Windows `%USERPROFILE%\Videos` (an empty path when unset, as the old code did);
/// elsewhere the localised XDG videos folder (`dirs`), else `$HOME/Videos`.
pub fn video_dir() -> PathBuf {
    #[cfg(not(windows))]
    if let Some(d) = dirs::video_dir().filter(|d| d.is_absolute()) {
        return d;
    }
    resolve(Os::HOST, &real_env, Dir::Video).unwrap_or_else(|| PathBuf::from("Videos"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn windows_roots_match_today() {
        let e = env(&[("APPDATA", r"C:\Users\x\AppData\Roaming"), ("LOCALAPPDATA", r"C:\Users\x\AppData\Local"), ("USERPROFILE", r"C:\Users\x")]);
        let r = |d| resolve(Os::Windows, &e, d);
        assert_eq!(r(Dir::Config), Some(PathBuf::from(r"C:\Users\x\AppData\Roaming").join("recorder-rs")));
        assert_eq!(r(Dir::Data), Some(PathBuf::from(r"C:\Users\x\AppData\Local").join("recorder-rs")));
        assert_eq!(r(Dir::State), r(Dir::Data), "Windows state is the data dir");
        assert_eq!(r(Dir::Runtime), None);
        assert_eq!(r(Dir::Video), Some(PathBuf::from(r"C:\Users\x").join("Videos")));
        // a missing or empty variable is "no such dir"; `config_file_with` then keeps the relative `recorder-rs` prefix (see below)
        assert_eq!(resolve(Os::Windows, &env(&[]), Dir::Config), None);
        assert_eq!(resolve(Os::Windows, &env(&[("APPDATA", "")]), Dir::Config), None);
    }

    #[test]
    fn config_file_keeps_the_app_folder_prefix_when_the_variable_is_missing() {
        let set = env(&[("APPDATA", r"C:\R")]);
        assert_eq!(config_file_with(Os::Windows, &set, "settings.json"), PathBuf::from(r"C:\R").join("recorder-rs").join("settings.json"));
        // unset or empty APPDATA: the old code wrote `recorder-rs\settings.json` relative to the working directory
        let want = PathBuf::from("recorder-rs").join("settings.json");
        assert_eq!(config_file_with(Os::Windows, &env(&[]), "settings.json"), want);
        assert_eq!(config_file_with(Os::Windows, &env(&[("APPDATA", "")]), "settings.json"), want);
        assert_eq!(config_file_with(Os::Linux, &env(&[]), "settings.json"), want);
    }

    #[test]
    fn linux_follows_xdg_then_home() {
        let full = env(&[
            ("XDG_CONFIG_HOME", "/x/c"),
            ("XDG_DATA_HOME", "/x/d"),
            ("XDG_STATE_HOME", "/x/s"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("HOME", "/home/u"),
        ]);
        let r = |e: &dyn Fn(&str) -> Option<String>, d| resolve(Os::Linux, e, d);
        assert_eq!(r(&full, Dir::Config), Some(PathBuf::from("/x/c/recorder-rs")));
        assert_eq!(r(&full, Dir::Data), Some(PathBuf::from("/x/d/recorder-rs")));
        assert_eq!(r(&full, Dir::State), Some(PathBuf::from("/x/s/recorder-rs")));
        assert_eq!(r(&full, Dir::Runtime), Some(PathBuf::from("/run/user/1000/recorder-rs")));
        assert_eq!(r(&full, Dir::Video), Some(PathBuf::from("/home/u/Videos")));
        let home = env(&[("HOME", "/home/u")]);
        assert_eq!(r(&home, Dir::Config), Some(PathBuf::from("/home/u/.config/recorder-rs")));
        assert_eq!(r(&home, Dir::Data), Some(PathBuf::from("/home/u/.local/share/recorder-rs")));
        assert_eq!(r(&home, Dir::State), Some(PathBuf::from("/home/u/.local/state/recorder-rs")));
        // the runtime dir has no HOME fallback: a world-readable guess would be worse than none
        assert_eq!(r(&home, Dir::Runtime), None);
        // the XDG spec: empty or relative values are invalid and ignored
        let bad = env(&[("XDG_CONFIG_HOME", "rel/c"), ("XDG_STATE_HOME", ""), ("XDG_RUNTIME_DIR", "run"), ("HOME", "/home/u")]);
        assert_eq!(r(&bad, Dir::Config), Some(PathBuf::from("/home/u/.config/recorder-rs")));
        assert_eq!(r(&bad, Dir::State), Some(PathBuf::from("/home/u/.local/state/recorder-rs")));
        assert_eq!(r(&bad, Dir::Runtime), None);
    }

    #[test]
    fn linux_without_home_is_none() {
        for d in [Dir::Config, Dir::Data, Dir::State, Dir::Runtime, Dir::Video] {
            assert_eq!(resolve(Os::Linux, &env(&[]), d), None, "{d:?}");
            assert_eq!(resolve(Os::Linux, &env(&[("HOME", "")]), d), None, "{d:?} with empty HOME");
            assert_eq!(resolve(Os::Linux, &env(&[("HOME", "relative")]), d), None, "{d:?} with relative HOME");
        }
        // an explicit XDG dir does not need HOME
        assert_eq!(resolve(Os::Linux, &env(&[("XDG_STATE_HOME", "/s")]), Dir::State), Some(PathBuf::from("/s/recorder-rs")));
    }

    #[test]
    fn macos_uses_library_application_support() {
        let e = env(&[("HOME", "/Users/u")]);
        let support = PathBuf::from("/Users/u/Library/Application Support/recorder-rs");
        assert_eq!(resolve(Os::Macos, &e, Dir::Config), Some(support.clone()));
        assert_eq!(resolve(Os::Macos, &e, Dir::Data), Some(support.clone()));
        assert_eq!(resolve(Os::Macos, &e, Dir::State), Some(support));
        assert_eq!(resolve(Os::Macos, &e, Dir::Video), Some(PathBuf::from("/Users/u/Movies")));
        assert_eq!(resolve(Os::Macos, &e, Dir::Runtime), None);
        assert_eq!(resolve(Os::Macos, &env(&[]), Dir::Config), None);
    }

    #[test]
    fn macos_runtime_dir_is_a_short_folder_in_the_private_tmpdir() {
        let t = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T";
        let pairs = [("HOME", "/Users/u"), ("TMPDIR", t)];
        let e = env(&pairs);
        assert_eq!(resolve(Os::Macos, &e, Dir::Runtime), Some(PathBuf::from(t).join("rs")));
        // a trailing slash (macOS sets one) gives the same folder
        let slash = [("TMPDIR", "/var/folders/zz/yy/T/")];
        let e = env(&slash);
        assert_eq!(resolve(Os::Macos, &e, Dir::Runtime), Some(PathBuf::from("/var/folders/zz/yy/T/rs")));
        // no TMPDIR, empty or relative: no folder, and never a guessed /tmp
        for bad in [env(&[("HOME", "/Users/u")]), env(&[("TMPDIR", "")]), env(&[("TMPDIR", "T")])] {
            assert_eq!(resolve(Os::Macos, &bad, Dir::Runtime), None);
        }
        // the other kinds still need HOME and ignore TMPDIR
        assert_eq!(resolve(Os::Macos, &env(&[("TMPDIR", t)]), Dir::Config), None);
        // Linux and Windows ignore TMPDIR for the runtime dir
        assert_eq!(resolve(Os::Linux, &env(&[("TMPDIR", t), ("HOME", "/home/u")]), Dir::Runtime), None);
        assert_eq!(resolve(Os::Windows, &env(&[("TMPDIR", t)]), Dir::Runtime), None);
    }

    #[test]
    fn another_app_name_gets_its_own_folders() {
        let g = "recorder-gpui";
        let full = env(&[
            ("APPDATA", r"C:\R"),
            ("XDG_CONFIG_HOME", "/x/c"),
            ("XDG_DATA_HOME", "/x/d"),
            ("XDG_STATE_HOME", "/x/s"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(resolve_named(Os::Linux, &full, Dir::Config, g), Some(PathBuf::from("/x/c").join(g)));
        assert_eq!(resolve_named(Os::Linux, &full, Dir::State, g), Some(PathBuf::from("/x/s").join(g)));
        assert_eq!(resolve_named(Os::Linux, &full, Dir::Runtime, g), Some(PathBuf::from("/run/user/1000").join(g)));
        assert_eq!(resolve_named(Os::Windows, &full, Dir::Config, g), Some(PathBuf::from(r"C:\R").join(g)));
        // macOS: the socket-length short folder is `rsg` for any name other than the default
        let t = "/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T";
        let mac_pairs = [("HOME", "/Users/u"), ("TMPDIR", t)];
        let mac = env(&mac_pairs);
        assert_eq!(resolve_named(Os::Macos, &mac, Dir::Runtime, g), Some(PathBuf::from(t).join("rsg")));
        assert_eq!(resolve_named(Os::Macos, &mac, Dir::Runtime, "recorder-rs"), Some(PathBuf::from(t).join("rs")));
        // the default name is unchanged through `resolve`
        assert_eq!(resolve(Os::Linux, &full, Dir::Config), Some(PathBuf::from("/x/c/recorder-rs")));
        assert_eq!(resolve(Os::Macos, &mac, Dir::Runtime), Some(PathBuf::from(t).join("rs")));
    }

    #[test]
    fn no_state_dir_text_per_os() {
        if cfg!(windows) {
            assert_eq!(NO_STATE_DIR, "LOCALAPPDATA is not set");
        } else {
            assert_eq!(NO_STATE_DIR, "XDG_STATE_HOME and HOME are not set");
        }
    }

    #[test]
    fn host_facades_agree_with_resolve() {
        let real = |k: &str| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned());
        assert_eq!(config_dir(), resolve(Os::HOST, &real, Dir::Config));
        assert_eq!(data_dir(), resolve(Os::HOST, &real, Dir::Data));
        assert_eq!(state_dir(), resolve(Os::HOST, &real, Dir::State));
        assert_eq!(runtime_dir(), resolve(Os::HOST, &real, Dir::Runtime));
        // video_dir never panics and, when HOME is usable, ends in a folder name
        let v = video_dir();
        assert!(v.as_os_str().is_empty() || v.file_name().is_some(), "{v:?}");
    }
}
