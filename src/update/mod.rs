use std::path::Path;
use std::sync::atomic::AtomicBool;

pub mod release;
pub use release::{offer, parse_release, pick_assets};
pub mod verify;
pub use verify::{MinisignVerifier, Verifier};
pub mod source;
pub use source::{CurlDownloader, GithubSource};
#[cfg(any(test, feature = "update-mock"))]
pub use source::{MockDownloader, MockSource};
pub mod version;
pub mod install;
pub mod flow;
pub mod card;
pub use install::{cleanup_stale, DetachedRelauncher, FileInstaller, Installer, Relauncher};

pub const UPDATE_REPO: &str = "bangmaple/recorder-rs";
/// The minisign (Ed25519) public key every release is signed with.
pub const UPDATE_PUBKEY: &str = "RWSytdmWjwqJ9L4koy26M34EvnQZNKVgSrvrfZH9417Dv0bKPasml8jA";
#[cfg(target_os = "linux")]
pub const EXE_ASSET: &str = "recorder-rs-x86_64.AppImage";
#[cfg(target_os = "linux")]
pub const SIG_ASSET: &str = "recorder-rs-x86_64.AppImage.minisig";
#[cfg(not(target_os = "linux"))]
pub const EXE_ASSET: &str = "recorder-rs.exe";
#[cfg(not(target_os = "linux"))]
pub const SIG_ASSET: &str = "recorder-rs.exe.minisig";
/// The Windows program is already over 200 MB.
pub const MAX_EXE: u64 = 536_870_912;
pub const MAX_SIG: u64 = 4096;

pub type Ver = (u64, u64, u64);

pub fn enabled(repo: &str, pubkey: &str) -> bool {
    !repo.is_empty() && !pubkey.is_empty()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub tag: String,
    pub version: Ver,
    pub notes: String,
    pub html_url: String,
    pub prerelease: bool,
    pub draft: bool,
    pub assets: Vec<Asset>,
}

pub trait ReleaseSource: Send + Sync {
    fn latest(&self) -> Result<Release, UpdateError>;
}

/// Writes `<dest>.part` (never `dest`, which must not exist) and returns the final URL after redirects.
pub trait Downloader: Send + Sync {
    fn fetch(&self, url: &str, max: u64, dest: &Path, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Result<String, UpdateError>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateError {
    Disabled,
    Network(String),
    RateLimited { reset_epoch: u64 },
    NoRelease,
    Malformed(String),
    NoAsset,
    TooLarge,
    BadHost(String),
    BadSize,
    BadDigest,
    BadSignature,
    Busy,
    Install(String),
    /// The app folder is not writable; the text holds the folder path and is never shown.
    NoWriteAccess(String),
    /// Both renames failed and the old program could not be put back. Only the two file names are shown; `why` and
    /// the folders are for logs.
    RestoreFailed { backup: std::path::PathBuf, target: std::path::PathBuf, why: String },
    Cancelled,
    NotNewer,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_when_either_constant_empty() {
        assert!(!enabled("", "RWx"));
        assert!(!enabled("o/r", ""));
        assert!(enabled("o/r", "RWx"));
        assert_eq!(UPDATE_REPO, "bangmaple/recorder-rs");
        assert!(UPDATE_PUBKEY.starts_with("RW") && enabled(UPDATE_REPO, UPDATE_PUBKEY));
    }
}
