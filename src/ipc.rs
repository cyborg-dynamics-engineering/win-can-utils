//! Platform-specific client transport using the same CAN framing on both OSes.
#[cfg(windows)]
pub use crosscan::win_can::WindowsCan as IpcCan;

#[cfg(unix)]
pub use unix_client::IpcCan;

#[cfg(unix)]
mod unix_client {
    use crosscan::{CanInterface, can::CanFrame};
    use std::io;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixStream,
    };

    pub struct IpcCan {
        reader: Option<BufReader<UnixStream>>,
        writer: Option<UnixStream>,
    }

    fn connect(channel: &str, direction: &str) -> io::Result<UnixStream> {
        let stream =
            std::os::unix::net::UnixStream::connect(crate::unix::socket_path(channel, direction)?)?;
        stream.set_nonblocking(true)?;
        UnixStream::from_std(stream)
    }

    impl IpcCan {
        pub fn open_read_only(channel: &str) -> io::Result<Self> {
            Ok(Self {
                reader: Some(BufReader::new(connect(channel, "out")?)),
                writer: None,
            })
        }
        pub fn open_write_only(channel: &str) -> io::Result<Self> {
            Ok(Self {
                reader: None,
                writer: Some(connect(channel, "in")?),
            })
        }
    }

    impl CanInterface for IpcCan {
        fn open(channel: &str) -> io::Result<Self> {
            Ok(Self {
                reader: Some(BufReader::new(connect(channel, "out")?)),
                writer: Some(connect(channel, "in")?),
            })
        }
        async fn read_frame(&mut self) -> io::Result<CanFrame> {
            let reader = self
                .reader
                .as_mut()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "No read connection"))?;
            let length = reader.read_u8().await? as usize;
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await?;
            let (frame, consumed) = bincode::serde::decode_from_slice::<CanFrame, _>(
                &bytes,
                bincode::config::standard(),
            )
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if consumed != length || frame.dlc() > 8 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid CAN frame",
                ));
            }
            Ok(frame)
        }
        async fn write_frame(&mut self, frame: CanFrame) -> io::Result<()> {
            let writer = self.writer.as_mut().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "No write connection")
            })?;
            let mut bytes = bincode::serde::encode_to_vec(frame, bincode::config::standard())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            bytes.push(b'\n');
            writer.write_all(&bytes).await
        }
    }
}
