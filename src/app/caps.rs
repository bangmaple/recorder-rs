//! Capability reasons as the pages show them: empty = available, else the disabled reason (translated).

use crate::platform::caps::{self, Capability, Support};

/// The reason as shown: translated when it is a known msgid, empty for a supported feature.
pub fn reason(s: Support) -> String {
    match s {
        Support::Yes => String::new(),
        Support::No(why) => crate::i18n::tr_known(why).into_owned(),
    }
}

/// Every capability's reason, asked once per language.
#[derive(Default)]
pub struct Reasons(Vec<(Capability, String)>);

impl Reasons {
    pub fn new(support: impl Fn(Capability) -> Support) -> Reasons {
        Reasons(caps::ALL.iter().map(|&c| (c, reason(support(c)))).collect())
    }

    pub fn get(&self, c: Capability) -> &str {
        self.0.iter().find(|(x, _)| *x == c).map_or("", |(_, r)| r)
    }
}

/// The engine select cannot grey out one item: a saved "native" pick must not survive where it cannot run.
pub fn correct_engine(engine_index: i32, native: Support) -> i32 {
    if matches!(native, Support::No(_)) && engine_index == 1 { 0 } else { engine_index }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_native_engine_is_corrected() {
        assert_eq!((correct_engine(1, Support::No("x")), correct_engine(1, Support::Yes), correct_engine(0, Support::No("x"))), (0, 1, 0));
    }

    #[test]
    fn reasons_cover_every_capability() {
        let r = Reasons::new(|_| Support::No("x"));
        assert!(caps::ALL.iter().all(|&c| !r.get(c).is_empty()));
    }
}
