pub mod release;
pub use release::{offer, parse_release, pick_assets};
pub mod verify;
pub use verify::{MinisignVerifier, Verifier};
pub mod version;

pub const UPDATE_REPO: &str = "";
pub const UPDATE_PUBKEY: &str = "";
pub const EXE_ASSET: &str = "recorder-rs.exe";
pub const SIG_ASSET: &str = "recorder-rs.exe.minisig";
pub const MAX_EXE: u64 = 67_108_864;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_when_either_constant_empty() {
        assert!(!enabled("", "RWx"));
        assert!(!enabled("o/r", ""));
        assert!(enabled("o/r", "RWx"));
        assert!(!enabled(UPDATE_REPO, UPDATE_PUBKEY), "ships disabled");
    }
}
