//! Narrow per-OS facades. Leaf module: nothing here refers back to `ui`, `engine` or `control`.
//! Rule: a facade function has the same signature on every OS; the Windows backend is the old code moved verbatim,
//! the other OSes get a real implementation or an honest "unsupported" answer (see `caps`).
pub mod caps;
pub mod locale;
pub mod net;
pub mod open;
pub mod paths;
pub mod process;
pub mod single_instance;
pub mod thread;
pub mod volume;
