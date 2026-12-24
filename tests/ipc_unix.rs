#![cfg(unix)]
//! Exercise the real client/server framing without requiring a CAN bus.
use crosscan::{CanInterface, can::CanFrame};
use std::{io, time::Duration};
use tokio::{io::AsyncReadExt, sync::mpsc, task::JoinHandle};
use win_can_utils::{instance_lock::InstanceLock, ipc::IpcCan, thread_manager_async::*};

struct Tasks(Vec<JoinHandle<io::Result<()>>>);
impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

async fn connect(channel: &str, read: bool) -> IpcCan {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = if read {
                IpcCan::open_read_only(channel)
            } else {
                IpcCan::open_write_only(channel)
            };
            if let Ok(client) = result {
                return client;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("server did not start")
}

#[tokio::test]
async fn clients_exchange_frames_reconnect_and_read_config() -> io::Result<()> {
    let channel = format!("ipc-test-{}", std::process::id());
    let _reservation = InstanceLock::acquire("pipe", &channel)?;
    let (incoming_tx, mut incoming_rx) = mpsc::channel(100);
    let (outgoing_tx, outgoing_rx) = mpsc::channel(100);
    let _tasks = Tasks(vec![
        tokio::spawn(start_ipc_reader(channel.clone(), incoming_tx)),
        tokio::spawn(start_ipc_writer(channel.clone(), outgoing_rx)),
        tokio::spawn(start_ipc_config_handler(
            channel.clone(),
            CanServerConfig {
                bitrate: Some(500_000),
                version: "test".into(),
            },
        )),
    ]);
    let mut writer = connect(&channel, false).await;
    let mut reader = connect(&channel, true).await;
    // Include newline bytes and length prefixes split across socket writes.
    for sequence in 0..32u8 {
        let frame = CanFrame::new(0x123, &[sequence, 10, 0, 255]).unwrap();
        writer.write_frame(frame.clone()).await?;
        let received = tokio::time::timeout(Duration::from_secs(2), incoming_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, frame);
        let mut bytes = bincode::serde::encode_to_vec(&frame, bincode::config::standard()).unwrap();
        bytes.insert(0, bytes.len() as u8);
        outgoing_tx.send(bytes[..1].to_vec()).await.unwrap();
        outgoing_tx.send(bytes[1..].to_vec()).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), reader.read_frame())
                .await
                .unwrap()?,
            frame
        );
    }
    drop(writer);
    let mut writer = connect(&channel, false).await;
    let remote = CanFrame::new_remote(0x456, 8, false).unwrap();
    writer.write_frame(remote.clone()).await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), incoming_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        remote
    );
    for _ in 0..2 {
        let mut config = tokio::net::UnixStream::connect(win_can_utils::unix::socket_path(
            &channel,
            "config_out",
        )?)
        .await?;
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), config.read_to_end(&mut bytes))
            .await
            .unwrap()?;
        let config: CanServerConfig = serde_json::from_slice(&bytes)?;
        assert_eq!(config.bitrate, Some(500_000));
    }
    // A new reader must receive the frame that detects a previous disconnect.
    drop(reader);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut reader = connect(&channel, true).await;
    let mut bytes = bincode::serde::encode_to_vec(&remote, bincode::config::standard()).unwrap();
    bytes.insert(0, bytes.len() as u8);
    outgoing_tx.send(bytes).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), reader.read_frame())
            .await
            .unwrap()?,
        remote
    );
    Ok(())
}

#[test]
fn socket_names_are_safe_and_case_insensitive() {
    use win_can_utils::unix::socket_path;
    assert_eq!(
        socket_path("CAN0", "in").unwrap(),
        socket_path("can0", "in").unwrap()
    );
    for name in ["", "../can0", "/dev/cu.usbmodem", "a/b", "a\\b"] {
        assert!(socket_path(name, "in").is_err());
    }
}
