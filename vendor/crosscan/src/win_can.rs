pub use crate::local::{CanServerConfig, LocalCan as CyderCanWindows};

#[deprecated(note = "use crosscan::CyderCanWindows instead")]
pub type WindowsCan = CyderCanWindows;
