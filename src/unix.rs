//! Per-user local IPC paths shared by the server and clients.
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixListener;
use std::{fs, io, path::PathBuf};
use std::{
    future::poll_fn,
    task::{Poll, ready},
};
use tokio::io::unix::AsyncFd;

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
    let name = crosscan::local::endpoint(channel, direction)?;
    Ok(runtime_dir()?.join(format!("{name}.sock")))
}

/// Own a listening socket and remove it on normal task cancellation/shutdown.
/// The caller must hold the channel's InstanceLock before binding.
pub(crate) struct Listener {
    listener: AsyncFd<UnixListener>,
    path: PathBuf,
    inode: u64,
}
impl Listener {
    pub(crate) fn bind(channel: &str, direction: &str) -> io::Result<Self> {
        let path = socket_path(channel, direction)?;
        // Never unlink a live endpoint (including one owned by an older server).
        let listener = match UnixListener::bind(&path) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                use std::os::unix::fs::FileTypeExt;
                if !fs::symlink_metadata(&path)?.file_type().is_socket() {
                    return Err(e);
                }
                let probe = std::os::unix::net::UnixStream::connect(&path);
                if !matches!(probe, Err(ref err) if err.kind() == io::ErrorKind::ConnectionRefused)
                {
                    return Err(e);
                }
                fs::remove_file(&path)?;
                UnixListener::bind(&path)?
            }
            other => other?,
        };
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener: AsyncFd::new(listener)?,
            inode: fs::symlink_metadata(&path)?.ino(),
            path,
        })
    }
    pub(crate) async fn accept(&mut self) -> io::Result<tokio::net::UnixStream> {
        // A local connect can already have returned before Tokio reports
        // readiness. Check the backlog before dispatching a concurrent frame.
        let (stream, _) = poll_fn(|cx| {
            match self.listener.get_ref().accept() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return Poll::Ready(result),
            }
            loop {
                let mut guard = ready!(self.listener.poll_read_ready(cx))?;
                if let Ok(result) = guard.try_io(|fd| fd.get_ref().accept()) {
                    return Poll::Ready(result);
                }
            }
        })
        .await?;
        stream.set_nonblocking(true)?;
        tokio::net::UnixStream::from_std(stream)
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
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
        let mut listener = Listener::bind(&channel, "in")?;
        let client = tokio::net::UnixStream::connect(&path).await?;
        let _server = listener.accept().await?;
        drop(client);
        drop(listener);
        assert!(!path.exists());
        Ok(())
    }
}
