//! Local canserver transport shared by the macOS and Windows clients.
use crate::can::CanFrame;
use serde::{Deserialize, Serialize};
use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

#[cfg(unix)]
use tokio::net::UnixStream as Stream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient as Stream};

const IO_TIMEOUT: Duration = Duration::from_secs(3);
pub const ACCEPTED: u8 = 1;
pub const BUSY: u8 = 0;

/// Legacy names are case-insensitive. Never silently replace punctuation.
/// Isolate names ending in "_config" from the legacy config_out suffix.
pub fn endpoint(channel: &str, direction: &str) -> io::Result<String> {
    if channel.is_empty()
        || channel.len() > 40
        || !channel
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Use 1-40 ASCII letters, digits, underscores or hyphens for the channel name",
        ));
    }
    let channel = channel.to_ascii_lowercase();
    let (prefix, suffix) = match direction {
        "checked_in" => ("can2", "in"),
        "checked_out" => ("can2", "out"),
        "in" | "out" | "config_out" => (
            if direction == "out" && channel.ends_with("_config") {
                "canx"
            } else {
                "can"
            },
            direction,
        ),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid IPC direction",
            ));
        }
    };
    Ok(format!("{prefix}_{channel}_{suffix}"))
}

#[cfg(unix)]
fn path(channel: &str, direction: &str) -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let name = endpoint(channel, direction)?;
    let uid = unsafe { libc::geteuid() };
    let dir = std::path::PathBuf::from(format!("/tmp/win-can-utils-{uid}"));
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Insecure canserver directory",
        ));
    }
    Ok(dir.join(format!("{name}.sock")))
}

#[cfg(windows)]
fn path(channel: &str, direction: &str) -> io::Result<String> {
    Ok(format!(r"\\.\pipe\{}", endpoint(channel, direction)?))
}

#[cfg(windows)]
async fn connect_pipe(name: &str) -> io::Result<Stream> {
    let deadline = tokio::time::Instant::now() + IO_TIMEOUT;
    loop {
        match ClientOptions::new().open(name) {
            Err(e) if e.raw_os_error() == Some(231) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            result => return result,
        }
    }
}

async fn connect(channel: &str, direction: &str) -> io::Result<Stream> {
    let name = path(channel, direction)?;
    #[cfg(windows)]
    return connect_pipe(&name).await;
    #[cfg(unix)]
    return Stream::connect(name).await;
}

async fn admitted(channel: &str, direction: &str, checked: bool) -> io::Result<Stream> {
    if !checked {
        return connect(channel, direction).await;
    }
    let mut stream = connect(channel, &format!("checked_{direction}")).await?;
    match stream.read_u8().await? {
        ACCEPTED => Ok(stream),
        BUSY => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "CAN client limit reached",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid CAN admission response",
        )),
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CanServerConfig {
    pub bitrate: Option<u32>,
    pub version: String,
}

#[derive(Deserialize)]
struct ServerInfo {
    #[serde(flatten)]
    config: CanServerConfig,
    #[serde(default)]
    admission: bool,
}

async fn server_info(channel: &str) -> io::Result<ServerInfo> {
    let mut data = Vec::new();
    connect(channel, "config_out")
        .await?
        .take(256)
        .read_to_end(&mut data)
        .await?;
    if data.len() > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Oversized canserver config",
        ));
    }
    let info: ServerInfo =
        serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let version = semver::Version::parse(&info.config.version)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if !semver::VersionReq::parse(">=0.2, <0.3")
        .unwrap()
        .matches(&version)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("Expected cyder-can-utils 0.2.x, found {version}"),
        ));
    }
    Ok(info)
}

// A cancelled read must retain both the prefix and every consumed payload byte.
// AsyncReadExt::read is cancellation safe. Never keep progress on the future.
struct FrameReader<R> {
    stream: BufReader<R>,
    bytes: [u8; 256],
    filled: usize,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    fn new(stream: R) -> Self {
        Self {
            stream: BufReader::new(stream),
            bytes: [0; 256],
            filled: 0,
        }
    }

    async fn read(&mut self) -> io::Result<CanFrame> {
        if self.filled == 0 {
            self.bytes[0] = self.stream.read_u8().await?;
            self.filled = 1;
        }
        let end = 1 + usize::from(self.bytes[0]);
        while self.filled < end {
            let n = self.stream.read(&mut self.bytes[self.filled..end]).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Truncated CAN frame",
                ));
            }
            self.filled += n;
        }
        self.filled = 0;
        let (frame, used) =
            bincode::serde::decode_from_slice(&self.bytes[1..end], bincode::config::standard())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if used + 1 != end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Trailing CAN frame bytes",
            ));
        }
        Ok(frame)
    }
}

/// An independent reader, writer or duplex connection to a local CAN channel.
pub struct LocalCan {
    channel: String,
    reader: Option<FrameReader<Stream>>,
    writer: Option<Stream>,
}

impl LocalCan {
    pub(crate) async fn open_channel(channel: &str, read: bool, write: bool) -> io::Result<Self> {
        timeout(IO_TIMEOUT, async {
            let info = server_info(channel).await?;
            let mut client = Self {
                channel: channel.into(),
                reader: None,
                writer: None,
            };
            if read {
                client.reader = Some(FrameReader::new(
                    admitted(channel, "out", info.admission).await?,
                ));
            }
            if write {
                client.writer = Some(admitted(channel, "in", info.admission).await?);
            }
            Ok(client)
        })
        .await?
    }

    /// Open a reader with explicit admission on servers that support it.
    pub async fn connect_reader(channel: &str) -> io::Result<Self> {
        Self::open_channel(channel, true, false).await
    }

    /// Open a writer with explicit admission on servers that support it.
    pub async fn connect_writer(channel: &str) -> io::Result<Self> {
        Self::open_channel(channel, false, true).await
    }

    pub async fn get_config(&self) -> io::Result<CanServerConfig> {
        Ok(timeout(IO_TIMEOUT, server_info(&self.channel))
            .await??
            .config)
    }

    pub(crate) async fn read(&mut self) -> io::Result<CanFrame> {
        self.reader
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "No read connection"))?
            .read()
            .await
    }

    pub(crate) async fn write(&mut self, frame: CanFrame) -> io::Result<()> {
        if frame.is_error() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cannot transmit a CAN error event",
            ));
        }
        let mut bytes = bincode::serde::encode_to_vec(frame, bincode::config::standard())
            .map_err(io::Error::other)?;
        bytes.push(b'\n');
        // If cancelled mid-frame, close this writer rather than appending the
        // next frame to an incomplete record or retrying an ambiguous send.
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "No write connection"))?;
        timeout(IO_TIMEOUT, writer.write_all(&bytes)).await??;
        self.writer = Some(writer);
        Ok(())
    }
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::ServerOptions;

    #[tokio::test]
    async fn busy_pipe_opens_when_another_instance_is_ready() -> std::io::Result<()> {
        let name = format!(r"\\.\pipe\crosscan_busy_{}", std::process::id());
        let first = ServerOptions::new().create(&name)?;
        let _occupied = ClientOptions::new().open(&name)?;
        first.connect().await?;

        let pending = connect_pipe(&name);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("open did not wait for the busy pipe"),
            _ = tokio::task::yield_now() => {}
        }
        let second = ServerOptions::new().create(&name)?;
        let _client = tokio::time::timeout(Duration::from_secs(1), pending).await??;
        second.connect().await
    }
}

impl LocalCan {
    #[allow(dead_code)]
    pub(crate) fn legacy(channel: &str, read: bool, write: bool) -> io::Result<Self> {
        #[cfg(unix)]
        let connect = |direction| {
            let stream = std::os::unix::net::UnixStream::connect(path(channel, direction)?)?;
            stream.set_nonblocking(true)?;
            Stream::from_std(stream)
        };
        #[cfg(windows)]
        let connect = |direction| ClientOptions::new().open(path(channel, direction)?);
        Ok(Self {
            channel: channel.into(),
            reader: read
                .then(|| connect("out").map(FrameReader::new))
                .transpose()?,
            writer: write.then(|| connect("in")).transpose()?,
        })
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn endpoint_names_are_injective() {
        let mut names = std::collections::HashSet::new();
        for channel in [
            "can0",
            "can0_config",
            "can0_config_config",
            "can-a",
            "can_a",
        ] {
            for direction in ["in", "out", "config_out", "checked_in", "checked_out"] {
                assert!(names.insert(endpoint(channel, direction).unwrap()));
            }
        }
        assert_eq!(endpoint("CAN-A", "in").unwrap(), "can_can-a_in");
        assert!(endpoint("a/b", "in").is_err());
    }

    #[tokio::test]
    async fn resumes_read_after_cancellation_at_every_byte() {
        let frame = CanFrame::new_eff(0x12345, &[0, 10, 254, 255]).unwrap();
        let mut bytes = bincode::serde::encode_to_vec(&frame, bincode::config::standard()).unwrap();
        bytes.insert(0, bytes.len() as u8);
        for at in 1..bytes.len() {
            let (mut tx, rx) = tokio::io::duplex(128);
            let mut reader = FrameReader::new(rx);
            tx.write_all(&bytes[..at]).await.unwrap();
            tokio::select! {
                biased;
                _ = reader.read() => panic!("completed an incomplete frame"),
                _ = tokio::task::yield_now() => {}
            }
            assert_eq!(reader.filled, at);
            tx.write_all(&bytes[at..]).await.unwrap();
            tx.write_all(&bytes).await.unwrap();
            assert_eq!(reader.read().await.unwrap(), frame);
            assert_eq!(reader.read().await.unwrap(), frame);
        }
    }

    #[test]
    fn invalid_wire_frames_are_rejected() {
        let mut data = serde_json::to_value(CanFrame::new(1, &[1]).unwrap()).unwrap();
        for (key, value) in [
            ("id", serde_json::json!(0x923)),
            ("dlc", serde_json::json!(9)),
            ("is_error", serde_json::json!(true)),
            ("is_rtr", serde_json::json!(true)),
        ] {
            let mut invalid = data.clone();
            invalid[key] = value;
            assert!(serde_json::from_value::<CanFrame>(invalid).is_err());
        }
        data["is_extended"] = true.into();
        data["id"] = 0x20000000u32.into();
        assert!(serde_json::from_value::<CanFrame>(data).is_err());
    }
}
