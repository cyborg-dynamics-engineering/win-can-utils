//! Exercise both production transports without requiring a USB adapter.
use crosscan::{CanInterface, can::CanFrame};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};
use win_can_utils::{instance_lock::InstanceLock, ipc::IpcCan, thread_manager_async::*};

#[cfg(unix)]
type Stream = tokio::net::UnixStream;
#[cfg(windows)]
type Stream = tokio::net::windows::named_pipe::NamedPipeClient;

async fn raw(channel: &str, direction: &str) -> io::Result<Stream> {
    #[cfg(unix)]
    return Stream::connect(win_can_utils::unix::socket_path(channel, direction)?).await;
    #[cfg(windows)]
    return tokio::net::windows::named_pipe::ClientOptions::new()
        .open(format!(r"\\.\pipe\can_{channel}_{direction}"));
}

async fn config(channel: &str) -> io::Result<()> {
    let mut stream = raw(channel, "config_out").await?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await?;
    let config: CanServerConfig = serde_json::from_slice(&bytes)?;
    assert_eq!(config.bitrate, Some(500_000));
    Ok(())
}

fn packet(frame: &CanFrame) -> Vec<u8> {
    let mut bytes = bincode::serde::encode_to_vec(frame, bincode::config::standard()).unwrap();
    bytes.insert(0, bytes.len() as u8);
    bytes
}

#[tokio::test]
async fn concurrent_clients_share_one_channel() -> io::Result<()> {
    timeout(Duration::from_secs(10), exercise_clients()).await?
}

async fn exercise_clients() -> io::Result<()> {
    let name = format!("multi{}", std::process::id());
    let _lock = InstanceLock::acquire("pipe", &name)?;
    let (incoming, mut bus_tx) = mpsc::channel(4);
    let (bus_rx, outgoing) = mpsc::channel(4);
    let mut servers = JoinSet::new();
    servers.spawn(start_ipc_reader(name.clone(), incoming));
    servers.spawn(start_ipc_writer(name.clone(), outgoing));
    servers.spawn(start_ipc_config_handler(
        name.clone(),
        CanServerConfig {
            version: env!("CARGO_PKG_VERSION").into(),
            bitrate: Some(500_000),
        },
    ));

    // With no subscribers, even a full driver queue must drain. Reserving
    // all four slots ensures no pre-connection frames remain to be replayed.
    for _ in 0..16 {
        bus_rx
            .send(packet(&CanFrame::new(0x777, &[]).unwrap()))
            .await
            .unwrap();
    }
    drop(bus_rx.reserve_many(4).await.unwrap());

    // Allow the listeners to bind. Open both duplex clients back-to-back
    // without yielding to the server between the two connection attempts.
    let mut a = loop {
        match IpcCan::open(&name) {
            Ok(client) => break client,
            Err(e) if e.kind() == io::ErrorKind::NotFound => sleep(Duration::from_millis(5)).await,
            Err(e) => return Err(e),
        }
    };
    let mut b = IpcCan::open(&name)?;
    tokio::try_join!(config(&name), config(&name), config(&name))?;

    // An incomplete message must not block another writer or contaminate
    // that writer's decoder. A malformed client's error is also local.
    let mut partial = raw(&name, "in").await?;
    let remote = CanFrame::new_remote(0x345, 8, false).unwrap();
    let mut bytes = packet(&remote);
    bytes.remove(0);
    bytes.push(b'\n');
    partial.write_all(&bytes[..5]).await?;
    let mut bad = raw(&name, "in").await?;
    bad.write_all(&[255; 32]).await?;
    drop(bad);

    // Use a small common TX queue and consume concurrently to apply
    // backpressure. Only the order within each client's stream is specified.
    let send = async |client: &mut IpcCan, id| {
        for n in 0..128u8 {
            client
                .write_frame(CanFrame::new(id, &[10, n, 255]).unwrap())
                .await?;
        }
        Ok::<_, io::Error>(())
    };
    let receive = async {
        let mut next = [0u8; 2];
        for _ in 0..256 {
            let frame = bus_tx.recv().await.unwrap();
            let index = (frame.id() - 0x123) as usize;
            assert_eq!(frame.data(), [10, next[index], 255]);
            next[index] += 1;
        }
        assert_eq!(next, [128, 128]);
        Ok::<_, io::Error>(())
    };
    tokio::try_join!(send(&mut a, 0x123), send(&mut b, 0x124), receive)?;
    partial.write_all(&bytes[5..]).await?;
    assert_eq!(bus_tx.recv().await, Some(remote.clone()));

    // Inject bus traffic independently of TX. Both readers see the entire
    // ordered sequence, including timestamps and binary newlines.
    let frames: Vec<_> = (0..512u32)
        .map(|n| {
            let mut frame = CanFrame::new_eff(0x12345, &n.to_le_bytes()).unwrap();
            frame.set_timestamp(Some((1 << 32) + n as u64));
            frame
        })
        .collect();
    let read = async |client: &mut IpcCan| {
        for expected in &frames {
            assert_eq!(&client.read_frame().await?, expected);
        }
        Ok::<_, io::Error>(())
    };
    let publish = async {
        for frame in &frames {
            bus_rx.send(packet(frame)).await.unwrap();
        }
        Ok::<_, io::Error>(())
    };
    tokio::try_join!(publish, read(&mut a), read(&mut b))?;

    drop(a);
    let mut replacement = IpcCan::open(&name)?;
    replacement.write_frame(remote.clone()).await?;
    assert_eq!(bus_tx.recv().await, Some(remote.clone()));
    bus_rx.send(packet(&remote)).await.unwrap();
    assert_eq!(b.read_frame().await?, remote);
    assert_eq!(replacement.read_frame().await?, remote);
    assert!(servers.try_join_next().is_none());
    servers.shutdown().await;
    // Listener shutdown must also retire idle client tasks and their TX senders.
    assert_eq!(bus_tx.recv().await, None);
    assert!(b.read_frame().await.is_err());
    Ok(())
}

#[tokio::test]
async fn stalled_reader_is_disconnected_without_interrupting_fast_reader() -> io::Result<()> {
    timeout(Duration::from_secs(20), async {
        let name = format!("stalled{}", std::process::id());
        let _lock = InstanceLock::acquire("pipe", &name)?;
        let (bus, outgoing) = mpsc::channel(32);
        let mut servers = JoinSet::new();
        servers.spawn(start_ipc_writer(name.clone(), outgoing));
        let mut stalled = loop {
            match raw(&name, "out").await {
                Ok(client) => break client,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    sleep(Duration::from_millis(5)).await
                }
                Err(e) => return Err(e),
            }
        };
        let mut fast = IpcCan::open_read_only(&name)?;
        // Confirm both subscriptions before stalling one. On Windows the
        // completion port may still be delivering the two connection events.
        let initial = CanFrame::new(1, &[]).unwrap();
        let first = packet(&initial);
        sleep(Duration::from_millis(20)).await;
        bus.send(first.clone()).await.unwrap();
        let mut buf = vec![0; first.len()];
        stalled.read_exact(&mut buf).await?;
        assert_eq!(buf, first);
        assert_eq!(fast.read_frame().await?, initial);

        // Exceed socket/pipe buffering and the 4096-frame reader queue.
        // Pace each batch by the fast reader so a slow CI worker is fine.
        for batch in 0..256u32 {
            for n in 0..128 {
                let frame = CanFrame::new(2, &(batch * 128 + n).to_le_bytes()).unwrap();
                bus.send(packet(&frame)).await.unwrap();
            }
            for n in 0..128 {
                let frame = fast.read_frame().await?;
                assert_eq!(frame.data(), (batch * 128 + n).to_le_bytes());
            }
        }
        // Draining the old connection must reach EOF or a disconnect, never
        // silently resume after a gap.
        match tokio::io::copy(&mut stalled, &mut tokio::io::sink()).await {
            Ok(_) => {}
            // Windows can report ERROR_PIPE_NOT_CONNECTED without mapping
            // it to ErrorKind::NotConnected when draining a closed pipe.
            #[cfg(windows)]
            Err(e) if e.raw_os_error() == Some(233) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::NotConnected
                ) => {}
            Err(e) => return Err(e),
        }
        bus.send(first).await.unwrap();
        assert_eq!(fast.read_frame().await?, initial);
        servers.shutdown().await;
        Ok(())
    })
    .await?
}

fn config_for_test() -> CanServerConfig {
    CanServerConfig {
        bitrate: Some(500_000),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

#[tokio::test]
async fn full_server_rejects_excess_clients_without_delayed_transmission() -> io::Result<()> {
    timeout(Duration::from_secs(15), async {
        let name = format!("limit{}", std::process::id());
        let _lock = InstanceLock::acquire("pipe", &name)?;
        let (tx, mut rx) = mpsc::channel(4);
        let (_out, output) = mpsc::channel(4);
        let mut tasks = start_server(&name, config_for_test(), tx, output)?;
        let mut readers = Vec::new();
        for _ in 0..128 {
            readers.push(IpcCan::connect_reader(&name).await?);
        }
        assert!(matches!(
            IpcCan::connect_reader(&name).await,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock
        ));
        drop(readers);
        let mut writers = Vec::new();
        for _ in 0..128 {
            writers.push(IpcCan::connect_writer(&name).await?);
        }
        assert!(matches!(
            IpcCan::connect_writer(&name).await,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock
        ));
        let status = tokio::process::Command::new(env!("CARGO_BIN_EXE_cansend"))
            .args([&name, "123#01"])
            .kill_on_drop(true)
            .output()
            .await?;
        assert!(!status.status.success());
        // A legacy client can finish writing into the kernel buffer before it
        // sees rejection. Wait for rejection, then free a slot and check TX.
        let mut extra = raw(&name, "in").await?;
        let mut bytes = packet(&CanFrame::new(1, &[]).unwrap());
        bytes.remove(0);
        bytes.push(b'\n');
        let _ = extra.write_all(&bytes).await;
        assert!(extra.read_u8().await.is_err());
        drop(extra);
        writers.pop();
        let mut replacement = loop {
            match IpcCan::connect_writer(&name).await {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(5)).await
                }
                result => break result?,
            }
        };
        let frame = CanFrame::new(2, &[3]).unwrap();
        replacement.write_frame(frame.clone()).await?;
        assert_eq!(rx.recv().await.unwrap().frame, frame);
        assert!(rx.try_recv().is_err());
        tasks.shutdown().await;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn overlapping_channel_names_are_isolated_and_readers_are_admitted() -> io::Result<()> {
    timeout(Duration::from_secs(10), async {
        let base = format!("test-bus{}", std::process::id());
        let names = [
            base.clone(),
            format!("{base}_config"),
            format!("{base}_config_config"),
            base.replace('-', "_"),
        ];
        let mut servers = Vec::new();
        for name in &names {
            let lock = InstanceLock::acquire("pipe", name)?;
            let (tx, rx) = mpsc::channel(4);
            let (out, output) = mpsc::channel(4);
            let tasks = start_server(name, config_for_test(), tx, output)?;
            servers.push((lock, tasks, rx, out));
        }
        for (i, name) in names.iter().enumerate() {
            config(name).await?;
            let mut reader = IpcCan::connect_reader(name).await?;
            let mut writer = IpcCan::connect_writer(name).await?;
            let frame = CanFrame::new(i as u32, &[10]).unwrap();
            writer.write_frame(frame.clone()).await?;
            let (_, _, rx, out) = &mut servers[i];
            assert_eq!(rx.recv().await.unwrap().frame, frame);
            out.send(packet(&frame)).await.unwrap();
            assert_eq!(reader.read_frame().await?, frame);
        }
        for (_, tasks, _, _) in &mut servers {
            tasks.shutdown().await;
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn failed_startup_releases_partial_bindings() -> io::Result<()> {
    let name = format!("partial{}", std::process::id());
    let _lock = InstanceLock::acquire("pipe", &name)?;
    let config_task = tokio::spawn(start_ipc_config_handler(name.clone(), config_for_test()));
    timeout(Duration::from_secs(2), async {
        while config(&name).await.is_err() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let (tx, _rx) = mpsc::channel(1);
    let (_out, output) = mpsc::channel(1);
    assert!(start_server(&name, config_for_test(), tx, output).is_err());
    config(&name).await?;
    assert!(raw(&name, "in").await.is_err());
    assert!(raw(&name, "out").await.is_err());
    config_task.abort();
    let _ = config_task.await;
    Ok(())
}

#[tokio::test]
async fn cli_sends_extended_frame_and_reports_lost_stream() -> io::Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::Command;
    timeout(Duration::from_secs(10), async {
        let name = format!("cli{}", std::process::id());
        let _lock = InstanceLock::acquire("pipe", &name)?;
        let (tx, mut rx) = mpsc::channel(1);
        let (_out, output) = mpsc::channel(1);
        let mut tasks = start_server(&name, config_for_test(), tx, output)?;
        let mut dump = Command::new(env!("CARGO_BIN_EXE_candump"))
            .arg(&name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut lines = BufReader::new(dump.stdout.take().unwrap()).lines();
        while let Some(line) = lines.next_line().await? {
            if line.starts_with("Connected to ") {
                break;
            }
        }
        let result = Command::new(env!("CARGO_BIN_EXE_cansend"))
            .args([&name, "00000123#AA"])
            .kill_on_drop(true)
            .output()
            .await?;
        assert!(result.status.success(), "{:?}", result.stderr);
        assert_eq!(
            rx.recv().await.unwrap().frame,
            CanFrame::new_eff(0x123, &[0xaa]).unwrap()
        );
        tasks.shutdown().await;
        let result = dump.wait_with_output().await?;
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Error reading from"));
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn stalled_partial_writer_times_out_without_blocking_other_clients() -> io::Result<()> {
    timeout(Duration::from_secs(6), async {
        let name = format!("fragment{}", std::process::id());
        let _lock = InstanceLock::acquire("pipe", &name)?;
        let (tx, mut rx) = mpsc::channel(1);
        let (_out, output) = mpsc::channel(1);
        let mut tasks = start_server(&name, config_for_test(), tx, output)?;
        let mut stalled = raw(&name, "in").await?;
        stalled.write_all(&[0x21]).await?;
        let mut other = IpcCan::connect_writer(&name).await?;
        let good = CanFrame::new(0x321, &[123]).unwrap();
        other.write_frame(good.clone()).await?;
        assert_eq!(rx.recv().await.unwrap().frame, good);
        assert!(stalled.read_u8().await.is_err());
        other.write_frame(good.clone()).await?;
        assert_eq!(rx.recv().await.unwrap().frame, good);
        assert!(rx.try_recv().is_err());
        tasks.shutdown().await;
        Ok(())
    })
    .await?
}
