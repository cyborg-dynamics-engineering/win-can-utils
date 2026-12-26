/// Provides the SlcanDriver that exposes a serial port as a CAN interface.
use async_trait::async_trait;
use crosscan::can::CanFrame;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, split};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_serial::SerialStream;

use crate::drivers::CanDriver;

pub struct SlcanDriver {
    reader: Mutex<SerialReader>,
    writer: Mutex<tokio::io::WriteHalf<SerialStream>>,
    configured_bitrate: Option<u32>,
}

struct SerialReader {
    stream: tokio::io::ReadHalf<SerialStream>,
    decoder: LineDecoder,
}

#[derive(Default)]
struct LineDecoder {
    partial: Vec<u8>,
    discarding: bool,
    timestamp_high: u32,
}

impl LineDecoder {
    fn push(&mut self, bytes: &[u8]) -> Vec<CanFrame> {
        let mut frames = Vec::new();
        for chunk in bytes.split_inclusive(|b| *b == b'\r') {
            // Discard an entire oversized line, including a valid-looking tail.
            if self.partial.len() + chunk.len() > 64 {
                self.discarding = true;
            }
            if !self.discarding {
                self.partial.extend_from_slice(chunk);
            }
            if chunk.ends_with(b"\r") {
                if !self.discarding
                    && let Some(frame) = Self::parse(&mut self.timestamp_high, &self.partial)
                {
                    frames.push(frame);
                }
                self.partial.clear();
                self.discarding = false;
            }
        }
        frames
    }

    fn parse(timestamp_high: &mut u32, line: &[u8]) -> Option<CanFrame> {
        fn hex(bytes: &[u8]) -> Option<u32> {
            if !bytes.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            u32::from_str_radix(std::str::from_utf8(bytes).ok()?, 16).ok()
        }
        let line = line.strip_suffix(b"\r")?;
        let (extended, remote) = match line.first()? {
            b't' => (false, false),
            b'T' => (true, false),
            b'r' => (false, true),
            b'R' => (true, true),
            b'J' if line.len() == 1 => {
                *timestamp_high = timestamp_high.wrapping_add(1);
                return None;
            }
            _ => return None,
        };
        let dlc_at = if extended { 9 } else { 4 };
        let id = hex(line.get(1..dlc_at)?)?;
        let dlc = usize::from(line.get(dlc_at)?.checked_sub(b'0')?);
        if dlc > 8 {
            return None;
        }
        let start = dlc_at + 1;
        let end = if remote { start } else { start + 2 * dlc };
        let timestamp = match line.get(end..)? {
            [] => None,
            ts if ts.len() == 8 => Some((u64::from(*timestamp_high) << 32) | u64::from(hex(ts)?)),
            ts if ts.len() == 4 => Some(u64::from(hex(ts)?) * 1000),
            _ => return None,
        };
        let mut frame = if remote {
            CanFrame::new_remote(id, dlc, extended).ok()?
        } else {
            let mut data = [0; 8];
            for (i, pair) in line[start..end].as_chunks::<2>().0.iter().enumerate() {
                data[i] = hex(pair)? as u8;
            }
            if extended {
                CanFrame::new_eff(id, &data[..dlc]).ok()?
            } else {
                CanFrame::new(id, &data[..dlc]).ok()?
            }
        };
        frame.set_timestamp(timestamp);
        Some(frame)
    }
}

fn bitrate_command(bitrate: u32) -> io::Result<&'static [u8]> {
    Ok(match bitrate {
        10_000 => b"S0\r",
        20_000 => b"S1\r",
        50_000 => b"S2\r",
        100_000 => b"S3\r",
        125_000 => b"S4\r",
        250_000 => b"S5\r",
        500_000 => b"S6\r",
        800_000 => b"S7\r",
        1_000_000 => b"S8\r",
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Unsupported CAN bitrate: {}", bitrate),
            ));
        }
    })
}

fn encode(frame: &CanFrame) -> io::Result<String> {
    if frame.is_error() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Cannot transmit CAN error events",
        ));
    }
    let kind = match (frame.is_extended(), frame.is_rtr()) {
        (false, false) => 't',
        (true, false) => 'T',
        (false, true) => 'r',
        (true, true) => 'R',
    };
    let width = if frame.is_extended() { 8 } else { 3 };
    let mut cmd = format!("{kind}{:0width$X}{}", frame.id(), frame.dlc());
    if !frame.is_rtr() {
        for byte in frame.data() {
            cmd.push_str(&format!("{byte:02X}"));
        }
    }
    cmd.push('\r');
    Ok(cmd)
}

impl SlcanDriver {
    pub async fn open(port_name: &str) -> io::Result<Self> {
        Ok(Self::from_stream(SerialStream::open(&tokio_serial::new(
            port_name, 2_500_000,
        ))?))
    }

    fn from_stream(port: SerialStream) -> Self {
        let (reader, writer) = split(port);
        Self {
            reader: Mutex::new(SerialReader {
                stream: reader,
                decoder: LineDecoder::default(),
            }),
            writer: Mutex::new(writer),
            configured_bitrate: None,
        }
    }

    pub async fn get_measured_bitrate(&mut self) -> io::Result<u32> {
        const SUPPORTED_BITRATES: [u32; 9] = [
            10_000, 20_000, 50_000, 100_000, 125_000, 250_000, 500_000, 800_000, 1_000_000,
        ];
        let reader = self.reader.get_mut();
        reader.decoder = LineDecoder::default();
        let mut buf = [0; 4];
        timeout(Duration::from_millis(500), async {
            let writer = self.writer.get_mut();
            writer.write_all(b"B\r").await?;
            writer.flush().await?;
            reader.stream.read_exact(&mut buf).await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Timeout reading SLCAN bitrate"))??;
        let actual = u32::from_le_bytes(buf);
        if actual < 5000 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Error detecting bitrate. Has the device been modified correctly?",
            ));
        }

        // Find closest supported bitrate
        let closest = *SUPPORTED_BITRATES
            .iter()
            .min_by_key(|&&rate| (rate as i64 - actual as i64).abs())
            .unwrap();

        Ok(closest)
    }

    pub async fn get_version(&mut self) -> std::io::Result<String> {
        let reader = self.reader.get_mut();
        reader.decoder = LineDecoder::default();
        timeout(Duration::from_millis(100), async {
            let writer = self.writer.get_mut();
            writer.write_all(b"V\r").await?;
            writer.flush().await?;
            let mut input = BufReader::new(&mut reader.stream);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                let n = (&mut input).take(256).read_until(b'\r', &mut buf).await?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                if !buf.ends_with(b"\r") {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Invalid SLCAN version response",
                    ));
                }
                if n == 1 || matches!(buf[0], b't' | b'T' | b'r' | b'R') {
                    continue;
                }
                return Ok(String::from_utf8_lossy(&buf).trim().to_string());
            }
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Timeout reading SLCAN version"))?
    }
}

#[async_trait]
impl CanDriver for SlcanDriver {
    /// Enable timestamp support on the SLCAN device
    async fn enable_timestamp(&mut self) -> std::io::Result<()> {
        let mut writer = self.writer.lock().await;
        writer.write_all(b"Z1\r").await?;
        Ok(())
    }

    async fn set_bitrate(&mut self, bitrate: u32) -> std::io::Result<()> {
        let cmd = bitrate_command(bitrate)?;
        self.configured_bitrate = Some(bitrate);
        let mut writer = self.writer.lock().await;
        writer.write_all(cmd).await
    }

    async fn open_channel(&mut self) -> std::io::Result<()> {
        let mut writer = self.writer.lock().await;
        writer.write_all(b"O\r").await // Open CAN channel
    }

    async fn send_frame(&self, frame: &CanFrame) -> std::io::Result<()> {
        let cmd = encode(frame)?;
        self.writer.lock().await.write_all(cmd.as_bytes()).await
    }

    async fn read_frames(&self) -> io::Result<Vec<CanFrame>> {
        let mut buf = [0; 4096];
        let mut reader = self.reader.lock().await;
        let n = reader.stream.read(&mut buf).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(reader.decoder.push(&buf[..n]))
    }

    /// Close the CAN channel cleanly
    async fn close_channel(&mut self) -> std::io::Result<()> {
        let mut writer = self.writer.lock().await;
        writer.write_all(b"C\r").await?;
        writer.flush().await?;
        Ok(())
    }

    async fn get_bitrate(&self) -> Option<u32> {
        self.configured_bitrate
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn idle_read_allows_concurrent_transmit() -> io::Result<()> {
        let (port, mut peer) = SerialStream::pair()?;
        let driver = SlcanDriver::from_stream(port);
        let read = driver.read_frames();
        tokio::pin!(read);
        tokio::select! { biased; _ = &mut read => panic!("unexpected read"), _ = tokio::task::yield_now() => {} }
        timeout(Duration::from_secs(2), async {
            driver
                .send_frame(&CanFrame::new(0x123, &[0xaa]).unwrap())
                .await?;
            let mut data = [0; 8];
            peer.read_exact(&mut data).await?;
            assert_eq!(&data, b"t1231AA\r");
            peer.write_all(b"t0010\r").await?;
            assert_eq!(read.await?, [CanFrame::new(1, &[]).unwrap()]);
            Ok::<_, io::Error>(())
        })
        .await?
    }

    #[tokio::test]
    async fn silent_bitrate_probe_has_a_real_deadline() -> io::Result<()> {
        let (port, _peer) = SerialStream::pair()?;
        let mut driver = SlcanDriver::from_stream(port);
        let result = timeout(Duration::from_secs(2), driver.get_measured_bitrate()).await?;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        Ok(())
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;
    #[test]
    fn short_and_oversized_lines_recover_at_delimiter() {
        let mut decoder = LineDecoder::default();
        assert!(
            decoder
                .push(b"t\rT0\rT12345678\rt1239\rt1231F\r")
                .is_empty()
        );
        for _ in 0..1000 {
            assert!(decoder.push(&[b'x'; 100]).is_empty());
        }
        assert!(decoder.partial.len() <= 64);
        assert!(decoder.push(b"t1231AA\rt12").is_empty());
        let frames = decoder.push(b"31FF\rR000001238\r");
        assert_eq!(
            frames,
            [
                CanFrame::new(0x123, &[255]).unwrap(),
                CanFrame::new_remote(0x123, 8, true).unwrap()
            ]
        );
    }

    #[test]
    fn commands_and_frames_round_trip() {
        assert_eq!(bitrate_command(500_000).unwrap(), b"S6\r");
        assert!(bitrate_command(123).is_err());
        assert!(encode(&CanFrame::new_error(0).unwrap()).is_err());
        for frame in [
            CanFrame::new(0x123, &[0, 255]).unwrap(),
            CanFrame::new_eff(0x1fffffff, &[0xaa; 8]).unwrap(),
            CanFrame::new_remote(0x123, 8, true).unwrap(),
            CanFrame::new_remote(0x321, 0, false).unwrap(),
        ] {
            let line = encode(&frame).unwrap();
            assert_eq!(LineDecoder::default().push(line.as_bytes()), [frame]);
        }
    }
}
