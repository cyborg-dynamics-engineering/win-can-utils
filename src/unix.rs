//! Per-user local IPC paths shared by the server and clients.
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::{fs, io, path::PathBuf};

pub fn runtime_dir() -> io::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    // Keep paths short enough for macOS's 104-byte sockaddr_un limit.
    let path = PathBuf::from(format!("/tmp/win-can-utils-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "IPC directory must be private and owned by the current user",
        ));
    }
    Ok(path)
}

pub fn socket_path(channel: &str, direction: &str) -> io::Result<PathBuf> {
    if channel.is_empty()
        || channel.len() > 40
        || !channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        || !matches!(direction, "in" | "out" | "config_out")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPC names must be 1-40 ASCII letters, digits, underscores or hyphens; use --name can0 for a serial device",
        ));
    }
    Ok(runtime_dir()?.join(format!(
        "can_{}_{direction}.sock",
        channel.to_ascii_lowercase()
    )))
}

/// Own a listening socket and remove it on normal task cancellation/shutdown.
/// The caller must hold the channel's InstanceLock before binding.
pub(crate) struct Listener {
    listener: tokio::net::UnixListener,
    path: PathBuf,
}
impl Listener {
    pub(crate) fn bind(channel: &str, direction: &str) -> io::Result<Self> {
        let path = socket_path(channel, direction)?;
        // A crashed server can leave a socket inode behind. Channel ownership
        // guarantees that no other current server is using this path.
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self {
            listener: tokio::net::UnixListener::bind(&path)?,
            path,
        })
    }
    pub(crate) async fn accept(&self) -> io::Result<tokio::net::UnixStream> {
        self.listener.accept().await.map(|(stream, _)| stream)
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_socket_is_replaced_and_removed_on_shutdown() -> io::Result<()> {
        let channel = format!("stale-test-{}", std::process::id());
        let _reservation = crate::instance_lock::InstanceLock::acquire("pipe", &channel)?;
        let path = socket_path(&channel, "in")?;
        let stale = std::os::unix::net::UnixListener::bind(&path)?;
        drop(stale);
        assert!(path.exists());
        let listener = Listener::bind(&channel, "in")?;
        let client = tokio::net::UnixStream::connect(&path).await?;
        let _server = listener.accept().await?;
        drop(client);
        drop(listener);
        assert!(!path.exists());
        Ok(())
    }
}
