pub use crate::local::{CanServerConfig, LocalCan as CyderCanMac};

#[deprecated(note = "use crosscan::CyderCanMac instead")]
pub type MacCan = CyderCanMac;
