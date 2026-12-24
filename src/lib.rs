/// Collection of supported CAN drivers.
pub mod drivers;
pub mod instance_lock;
#[cfg(windows)]
pub use drivers::PcanDriver;
pub use drivers::{CanDriver, GsUsbDriver, SlcanDriver};
pub mod ipc;
/// We'll create this instead of thread_manager.rs
pub mod thread_manager_async;
#[cfg(unix)]
pub mod unix;
