use clap::Parser;
use crosscan::{CanInterface, can::CanFrame};
use std::io;
use tokio::time::{Duration, sleep};
use win_can_utils::ipc::IpcCan;

/// Send a CAN frame to a local channel.
#[derive(Parser)]
#[command(name = "cansend", version)]
struct Args {
    /// CAN server name, e.g. can0
    channel: String,

    /// CAN frame to send, format: ID#DATA, e.g. 123#11223344 or 1ABCDEFC#11AA22
    frame: String,
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args = Args::parse();

    let frame = parse_cansend_frame(&args.frame)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid CAN frame"))?;
    let mut pipe = connect_pipe_retry(&args.channel).await?;
    pipe.write_frame(frame).await
}

async fn connect_pipe_retry(channel: &str) -> io::Result<IpcCan> {
    for _ in 0..4 {
        match IpcCan::connect_writer(channel).await {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                sleep(Duration::from_millis(500)).await
            }
            result => return result,
        }
    }
    IpcCan::connect_writer(channel).await
}

fn parse_cansend_frame(input: &str) -> Option<CanFrame> {
    let parts: Vec<&str> = input.split('#').collect();
    if parts.len() != 2 {
        eprintln!("Invalid frame format, expected ID#DATA");
        return None;
    }

    if parts[0].len() > 8 || !parts[0].bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let id = u32::from_str_radix(parts[0], 16).ok()?;
    let extended = parts[0].len() == 8 || id > 0x7FF;

    let data_str = parts[1];
    if data_str.len() > 16
        || !data_str.len().is_multiple_of(2)
        || !data_str.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let data = (0..data_str.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&data_str[i..i + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    if extended {
        CanFrame::new_eff(id, &data).ok()
    } else {
        CanFrame::new(id, &data).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn id_width_and_malformed_input() {
        assert!(!parse_cansend_frame("123#AA").unwrap().is_extended());
        assert!(parse_cansend_frame("00000123#AA").unwrap().is_extended());
        for input in [
            "123#0é0",
            "123#0",
            "123#+1",
            "20000000#",
            "123#000000000000000000",
        ] {
            assert!(parse_cansend_frame(input).is_none());
        }
    }
}
