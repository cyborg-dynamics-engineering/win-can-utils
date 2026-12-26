pub mod can;
use can::CanFrame;

/// A generic async CAN interface for reading and writing CAN frames
pub trait CanInterface: Sized {
    /// Opens a CAN interface
    fn open(interface: &str) -> std::io::Result<Self>;

    /// Read a single CAN frame from the interface
    fn read_frame(&mut self)
    -> impl std::future::Future<Output = std::io::Result<CanFrame>> + Send;

    /// Write a single CAN frame from the interface
    fn write_frame(
        &mut self,
        frame: CanFrame,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;
}

#[cfg(target_os = "macos")]
pub mod mac_can;
#[cfg(target_os = "macos")]
pub use mac_can::CyderCanMac;

#[cfg(target_os = "linux")]
pub mod lin_can;
#[cfg(target_os = "linux")]
pub use lin_can::CyderCanLinux;

#[cfg(target_os = "windows")]
pub mod win_can;
#[cfg(target_os = "windows")]
pub use win_can::CyderCanWindows;

pub mod local;
impl local::LocalCan {
    pub fn open_read_only(channel: &str) -> std::io::Result<Self> {
        Self::legacy(channel, true, false)
    }

    pub fn open_write_only(channel: &str) -> std::io::Result<Self> {
        Self::legacy(channel, false, true)
    }
}

impl CanInterface for local::LocalCan {
    fn open(channel: &str) -> std::io::Result<Self> {
        Self::legacy(channel, true, true)
    }
    async fn read_frame(&mut self) -> std::io::Result<CanFrame> {
        self.read().await
    }
    async fn write_frame(&mut self, frame: CanFrame) -> std::io::Result<()> {
        self.write(frame).await
    }
}
