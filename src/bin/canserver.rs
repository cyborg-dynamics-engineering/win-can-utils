use clap::Parser;
#[cfg(test)]
use crosscan::can::CanFrame;
use serialport::available_ports;
use std::io;
use std::io::IsTerminal;
use std::sync::Arc;
use tokio::signal;
use tokio::sync::mpsc;
#[cfg(windows)]
use win_can_utils::PcanDriver;
use win_can_utils::drivers::gs_usb::AdapterSelector;
use win_can_utils::instance_lock::InstanceLock;
use win_can_utils::thread_manager_async::{CanServerConfig, PendingTx};
use win_can_utils::{CanDriver, GsUsbDriver, SlcanDriver, thread_manager_async};

#[path = "canserver/adapters.rs"]
mod adapters;

/// Reserve an IPC name for this process. A kernel reservation prevents concurrent
/// starts from choosing the same name; pipe checks also detect older servers.
fn reserve_channel(requested: Option<&str>, base: &str) -> std::io::Result<(String, InstanceLock)> {
    if let Some(name) = requested.filter(|name| !name.eq_ignore_ascii_case("auto")) {
        crosscan::local::endpoint(name, "in")?;
        let reservation = InstanceLock::acquire("pipe", name)?;
        if ipc_channel_exists(name)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("CAN pipe {name} already exists"),
            ));
        }
        return Ok((name.into(), reservation));
    }
    let mut idx = 0;
    loop {
        let candidate = format!("{}{}", base, idx);
        match InstanceLock::acquire("pipe", &candidate) {
            Ok(reservation) => {
                if !ipc_channel_exists(&candidate)? {
                    return Ok((candidate, reservation));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(error) => return Err(error),
        }
        idx += 1;
    }
}

fn ipc_channel_exists(name: &str) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        let endpoint = crosscan::local::endpoint(name, "in")?;
        Ok(std::path::Path::new(&format!(r"\\.\pipe\{endpoint}")).exists())
    }
    #[cfg(unix)]
    {
        win_can_utils::unix::socket_path(name, "in")?;
        Ok(false)
    }
}

/// Share a CAN adapter with local readers and writers.
#[derive(Parser, Debug)]
#[command(name = "canserver", version)]
struct Cli {
    /// Supported drivers: gsusb, pcan, slcan
    driver: String,
    /// Driver channel or legacy gs_usb adapter selector; auto detects/selects
    #[arg(short = 'c', long = "channel", default_value = "auto")]
    channel: String,
    /// gs_usb adapter ID (bus:address/interface), serial number, or product name
    #[arg(long, conflicts_with = "channel")]
    device: Option<String>,
    /// Exact gs_usb serial number, optionally followed by /interface
    #[arg(long, conflicts_with_all = ["channel", "device", "index"])]
    serial: Option<String>,
    /// One-based gs_usb position in --list-adapters
    #[arg(long, conflicts_with_all = ["channel", "device"])]
    index: Option<std::num::NonZeroUsize>,
    /// IPC name, e.g. can0; defaults to the next free canN with --device or auto
    #[arg(long)]
    name: Option<String>,
    /// List connected gs_usb adapters, including unavailable ones, and exit
    #[arg(long, alias = "list")]
    list_adapters: bool,
    #[arg(short = 'b', long = "bitrate")]
    bitrate: Option<u32>,
}

/// Initialize PCAN driver from CLI args.
#[cfg(windows)]
async fn init_pcan(cli: &Cli) -> std::io::Result<Box<dyn CanDriver>> {
    // Try to open the PCAN channel (e.g., "USBBUS1")
    let mut pcan_driver = if cli.channel.eq_ignore_ascii_case("auto") {
        // Try common PCAN channels in order
        let common_channels = [
            "USBBUS1", "USBBUS2", "USBBUS3", "USBBUS4", "PCIBUS1", "PCIBUS2", "LANBUS1", "LANBUS2",
        ];

        let mut found: Option<PcanDriver> = None;
        for ch in &common_channels {
            if let Ok(driver) = PcanDriver::open(ch).await {
                // Try to actually initialize the hardware (set bitrate later)
                found = Some(driver);
                println!("Auto-detected PCAN channel: {}", ch);
                break;
            }
        }

        match found {
            Some(d) => d,
            None => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "Could not auto-detect a PCAN channel (tried USB, PCI, LAN).",
                ));
            }
        }
    } else {
        // User gave a channel explicitly
        match PcanDriver::open(&cli.channel).await {
            Ok(d) => d,
            Err(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!(
                        "Could not open PCAN channel {}. Is the device connected?",
                        &cli.channel
                    ),
                ));
            }
        }
    };

    // Close channel if left open (same pattern as SLCAN)
    let _ = pcan_driver.close_channel().await;

    // Pick bitrate from CLI or hardware
    let bitrate = match cli.bitrate {
        Some(b) => b,
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "No bitrate provided and failed to detect automatically. Use -b <bitrate>.",
            ));
        }
    };

    println!("PCAN Connected on {}", &cli.channel);

    pcan_driver.set_bitrate(bitrate).await?;
    pcan_driver.enable_timestamp().await?;
    pcan_driver.open_channel().await?;

    Ok(Box::new(pcan_driver))
}

async fn init_slcan(cli: &Cli) -> std::io::Result<Box<dyn CanDriver>> {
    let mut slcan_driver = if cli.channel.eq_ignore_ascii_case("auto") {
        // Enumerate all serial ports on the system
        let ports = available_ports().map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Failed to list serial ports: {}", e),
            )
        })?;

        if ports.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "No serial ports found on this system.",
            ));
        }

        let mut found: Option<SlcanDriver> = None;
        for p in ports {
            let port_name = p.port_name;
            println!("Trying SLCAN auto-detect on {}", port_name);

            if let Ok(mut driver) = SlcanDriver::open(&port_name).await {
                if driver.get_version().await.is_err() {
                    continue;
                }
                println!("Auto-detected SLCAN device on {}", port_name);
                found = Some(driver);
                break;
            }
        }

        match found {
            Some(d) => d,
            None => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "Could not auto-detect an SLCAN device (checked all available COM/tty ports).",
                ));
            }
        }
    } else {
        // User provided a channel manually
        match SlcanDriver::open(&cli.channel).await {
            Ok(d) => d,
            Err(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!(
                        "Could not open serial port {}. Is it an slcan device?",
                        &cli.channel
                    ),
                ));
            }
        }
    };

    slcan_driver.close_channel().await?;

    // Get slcan driver version
    let firmware_version = match slcan_driver.get_version().await {
        Ok(s) => s,
        Err(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "Failed to get version",
            ));
        }
    };

    let bitrate = match cli.bitrate {
        Some(b) => b,
        None => {
            let is_cyder_fw = firmware_version.starts_with("CYDER-CANABLE");
            if is_cyder_fw {
                match slcan_driver.get_measured_bitrate().await {
                    Ok(b) => {
                        println!("Using measured bitrate: {}", b);
                        b
                    }
                    Err(_) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            "Error retrieving measured bitrate. Try specifying it manually using the bitrate flag (-b)",
                        ));
                    }
                }
            } else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "No bitrate provided. Use the bitrate flag -b or upgrade to Cyder-Canable firmware for auto-bitrate detection.",
                ));
            }
        }
    };

    println!("SLCan Connected. FW Version: {}", firmware_version);

    slcan_driver.set_bitrate(bitrate).await?;
    slcan_driver.enable_timestamp().await?;
    slcan_driver.open_channel().await?;

    Ok(Box::new(slcan_driver))
}

async fn init_gsusb(cli: &Cli) -> std::io::Result<Box<dyn CanDriver>> {
    let bitrate = cli.bitrate.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::Other,
            "No bitrate provided. Specify one with -b <bitrate> for gs_usb devices.",
        )
    })?;

    let requested = cli.device.as_deref().unwrap_or(&cli.channel);
    let selected;
    let selector = if let Some(serial) = &cli.serial {
        AdapterSelector::Serial(serial)
    } else if let Some(index) = cli.index {
        AdapterSelector::Index(index)
    } else if requested.eq_ignore_ascii_case("auto") {
        selected = tokio::task::spawn_blocking(|| {
            let connected = GsUsbDriver::list_adapters()?;
            adapters::select_adapter(
                &connected,
                std::io::stdin().is_terminal(),
                &mut std::io::stdin().lock(),
                &mut std::io::stdout().lock(),
            )
        })
        .await
        .map_err(std::io::Error::other)??;
        AdapterSelector::Device(&selected)
    } else {
        AdapterSelector::Device(requested)
    };
    // Availability can change after the menu; open the chosen ID again and
    // report a race instead of silently substituting a different adapter.
    let mut driver = GsUsbDriver::open_selected(selector).await?;
    driver.close_channel().await?;

    println!("gs_usb connected to {}", driver.device_label());

    driver.set_bitrate(bitrate).await?;
    driver.enable_timestamp().await?;
    driver.open_channel().await?;

    Ok(Box::new(driver))
}

/// Resolve the requested driver implementation from the CLI arguments.
async fn initialize_driver(cli: &Cli) -> std::io::Result<Box<dyn CanDriver>> {
    match cli.driver.to_lowercase().as_str() {
        "slcan" => init_slcan(cli).await,
        #[cfg(windows)]
        "pcan" => init_pcan(cli).await,
        #[cfg(not(windows))]
        "pcan" => Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "PCAN is only supported on Windows; use gsusb or slcan on macOS.",
        )),
        "gsusb" | "gs_usb" => init_gsusb(cli).await,
        other => Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!(
                "Did not recognize driver specified: {}\nSupported drivers are: slcan, pcan, gsusb",
                other
            ),
        )),
    }
}

async fn forward_pipe_to_can(
    mut rx: mpsc::Receiver<PendingTx>,
    driver: Arc<dyn CanDriver>,
) -> io::Result<()> {
    while let Some(request) = rx.recv().await {
        if tokio::time::Instant::now() >= request.deadline {
            eprintln!(
                "Discarding expired CAN transmission for ID {:#x}",
                request.frame.id()
            );
            continue;
        }
        // Never retry a write that may have reached the device. An interrupted
        // serial command may be partial, so do not reuse the driver on failure.
        tokio::time::timeout_at(request.deadline, driver.send_frame(&request.frame))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "CAN transmission timed out"))??;
    }
    Err(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "CAN input listener closed",
    ))
}

async fn forward_can_to_pipe(
    driver: Arc<dyn CanDriver>,
    tx: mpsc::Sender<Vec<u8>>,
) -> io::Result<()> {
    let receive_notifier = driver.receive_notifier();
    loop {
        let frames = driver.read_frames().await?;
        if frames.is_empty() {
            if let Some(notifier) = &receive_notifier {
                notifier.notified().await;
            } else {
                tokio::task::yield_now().await;
            }
        }
        for frame in frames {
            let mut data = bincode::serde::encode_to_vec(frame, bincode::config::standard())
                .map_err(io::Error::other)?;
            let len = u8::try_from(data.len()).map_err(io::Error::other)?;
            data.insert(0, len);
            tx.send(data).await.map_err(|_| {
                io::Error::new(io::ErrorKind::BrokenPipe, "CAN output listener closed")
            })?;
        }
    }
}

async fn serve(channel: &str, driver: &Arc<dyn CanDriver>) -> io::Result<()> {
    let (output, outgoing) = mpsc::channel(100);
    let (incoming, input) = mpsc::channel(100);
    let config = CanServerConfig {
        bitrate: driver.get_bitrate().await,
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let mut tasks = thread_manager_async::start_server(channel, config, incoming, outgoing)?;
    tasks.spawn(forward_pipe_to_can(input, driver.clone()));
    tasks.spawn(forward_can_to_pipe(driver.clone(), output));
    println!("Created CAN server: {channel}");

    let result = tokio::select! {
        interrupted = signal::ctrl_c() => interrupted,
        finished = tasks.join_next() => match finished {
            Some(Ok(Err(e))) => Err(e),
            Some(Err(e)) => Err(io::Error::other(e)),
            _ => Err(io::Error::other("CAN server task stopped unexpectedly")),
        },
    };
    // Retire tasks and socket paths before releasing the resource reservations.
    tasks.shutdown().await;
    result
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    env_logger::init();
    let cli = Cli::parse();

    let is_gsusb = matches!(cli.driver.to_ascii_lowercase().as_str(), "gsusb" | "gs_usb");
    if !is_gsusb
        && (cli.device.is_some()
            || cli.index.is_some()
            || cli.serial.is_some()
            || cli.list_adapters)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "--device, --serial, --index and --list-adapters apply only to gsusb.",
        ));
    }
    if cli.list_adapters {
        return adapters::print_adapters(
            &GsUsbDriver::list_adapters()?,
            &mut std::io::stdout().lock(),
        );
    }
    let legacy_name = (cfg!(windows)
        && cli.device.is_none()
        && !cli.channel.eq_ignore_ascii_case("auto")
        && crosscan::local::endpoint(&cli.channel, "in").is_ok())
    .then_some(cli.channel.as_str());
    let (channel_name, _channel_reservation) =
        reserve_channel(cli.name.as_deref().or(legacy_name), "can")?;

    let mut driver: Arc<dyn CanDriver> = Arc::from(initialize_driver(&cli).await?);
    let result = serve(&channel_name, &driver).await;
    // Close on bind failure, task failure and Ctrl+C. Keep the original failure.
    let driver = Arc::get_mut(&mut driver)
        .ok_or_else(|| io::Error::other("Driver still in use after shutdown"))?;
    let close = tokio::time::timeout(std::time::Duration::from_secs(3), driver.close_channel())
        .await
        .map_err(io::Error::from)
        .and_then(std::convert::identity);
    result.and(close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use tokio::time::{Duration, sleep, timeout};

    #[derive(Default)]
    struct TestState {
        frames: StdMutex<VecDeque<CanFrame>>,
        sent: StdMutex<Vec<CanFrame>>,
        fail_read: bool,
        reads: AtomicUsize,
        ready: Arc<Notify>,
        read_started: Notify,
    }

    struct TestDriver {
        state: Arc<TestState>,
        // Enqueue during an empty read to exercise the read/wait race.
        frame_during_read: StdMutex<Option<CanFrame>>,
    }

    #[async_trait]
    impl CanDriver for TestDriver {
        async fn enable_timestamp(&mut self) -> io::Result<()> {
            Ok(())
        }
        async fn set_bitrate(&mut self, _: u32) -> io::Result<()> {
            Ok(())
        }
        async fn get_bitrate(&self) -> Option<u32> {
            Some(1_000_000)
        }
        async fn open_channel(&mut self) -> io::Result<()> {
            Ok(())
        }
        async fn close_channel(&mut self) -> io::Result<()> {
            Ok(())
        }

        async fn send_frame(&self, frame: &CanFrame) -> io::Result<()> {
            self.state.sent.lock().unwrap().push(frame.clone());
            Ok(())
        }

        async fn read_frames(&self) -> io::Result<Vec<CanFrame>> {
            if self.state.fail_read {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "test adapter disconnected",
                ));
            }
            self.state.reads.fetch_add(1, Ordering::SeqCst);
            self.state.read_started.notify_one();
            let mut queue = self.state.frames.lock().unwrap();
            let count = queue.len().min(1024);
            let frames: Vec<_> = queue.drain(..count).collect();
            let mut pending = self.frame_during_read.lock().unwrap();
            match (frames.is_empty(), pending.take()) {
                (true, Some(frame)) => {
                    queue.push_back(frame);
                    self.state.ready.notify_one();
                }
                (_, frame) => *pending = frame,
            }
            Ok(frames)
        }

        fn receive_notifier(&self) -> Option<Arc<Notify>> {
            Some(self.state.ready.clone())
        }
    }

    fn test_driver(
        state: &Arc<TestState>,
        frame_during_read: Option<CanFrame>,
    ) -> Arc<dyn CanDriver> {
        Arc::new(TestDriver {
            state: state.clone(),
            frame_during_read: StdMutex::new(frame_during_read),
        })
    }

    async fn next_frame(rx: &mut mpsc::Receiver<Vec<u8>>) -> CanFrame {
        let msg = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("frame forwarding stalled")
            .expect("forwarder closed");
        assert_eq!(usize::from(msg[0]), msg.len() - 1);
        let (frame, used) = bincode::serde::decode_from_slice::<CanFrame, _>(
            &msg[1..],
            bincode::config::standard(),
        )
        .unwrap();
        assert_eq!(used, msg.len() - 1);
        frame
    }

    #[tokio::test]
    async fn idle_rx_waits_without_polling_or_blocking_tx() {
        let state = Arc::new(TestState::default());
        let driver = test_driver(&state, None);
        let (tx, mut rx) = mpsc::channel(1);
        let forwarder = tokio::spawn(forward_can_to_pipe(driver.clone(), tx));
        timeout(Duration::from_secs(2), state.read_started.notified())
            .await
            .unwrap();
        sleep(Duration::from_millis(30)).await;
        assert_eq!(state.reads.load(Ordering::SeqCst), 1, "idle RX is polling");

        let frame = CanFrame::new(0x123, &[1, 2, 3]).unwrap();
        timeout(Duration::from_secs(2), async {
            driver.send_frame(&frame).await.unwrap();
        })
        .await
        .expect("idle RX held the driver lock");
        assert_eq!(*state.sent.lock().unwrap(), vec![frame.clone()]);

        state.frames.lock().unwrap().push_back(frame.clone());
        state.ready.notify_one();
        assert_eq!(next_frame(&mut rx).await, frame);
        forwarder.abort();
        let _ = forwarder.await;
    }

    #[tokio::test]
    async fn notification_between_empty_read_and_wait_is_retained() {
        let state = Arc::new(TestState::default());
        let frame = CanFrame::new_remote(0x321, 8, false).unwrap();
        let driver = test_driver(&state, Some(frame.clone()));
        let (tx, mut rx) = mpsc::channel(1);
        let forwarder = tokio::spawn(forward_can_to_pipe(driver, tx));
        assert_eq!(next_frame(&mut rx).await, frame);
        forwarder.abort();
        let _ = forwarder.await;
    }

    #[tokio::test]
    async fn full_pipe_queue_preserves_burst_order_and_allows_tx() {
        let state = Arc::new(TestState::default());
        let expected: Vec<_> = (0..4096u32)
            .map(|seq| {
                let mut frame = CanFrame::new_eff(0x12345, &seq.to_le_bytes()).unwrap();
                frame.set_timestamp(Some((1u64 << 32) - 2048 + u64::from(seq)));
                frame
            })
            .collect();
        state
            .frames
            .lock()
            .unwrap()
            .extend(expected.iter().cloned());
        let driver = test_driver(&state, None);
        // One queued frame forces backpressure on the very next frame.
        let (tx, mut rx) = mpsc::channel(1);
        let forwarder = tokio::spawn(forward_can_to_pipe(driver.clone(), tx));
        timeout(Duration::from_secs(2), state.read_started.notified())
            .await
            .unwrap();
        timeout(Duration::from_secs(2), async {
            driver.send_frame(&expected[0]).await.unwrap();
        })
        .await
        .expect("pipe backpressure held the driver lock");
        for frame in expected {
            assert_eq!(next_frame(&mut rx).await, frame);
        }
        assert!(rx.try_recv().is_err(), "duplicate frames");
        forwarder.abort();
        let _ = forwarder.await;
    }

    #[test]
    fn selector_flags_are_exclusive_and_one_based() {
        assert!(Cli::try_parse_from(["canserver", "gsusb", "--index", "0"]).is_err());
        assert!(
            Cli::try_parse_from(["canserver", "gsusb", "--index", "2", "--device", "1"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["canserver", "gsusb", "--serial", "1", "--channel", "auto"])
                .is_err()
        );
        assert_eq!(
            Cli::try_parse_from(["canserver", "gsusb", "--index", "1"])
                .unwrap()
                .index
                .unwrap()
                .get(),
            1
        );
        assert_eq!(
            Cli::try_parse_from(["canserver", "gsusb", "--serial", "00001"])
                .unwrap()
                .serial
                .as_deref(),
            Some("00001")
        );
    }

    #[tokio::test]
    async fn stale_transmit_is_never_sent() {
        let state = Arc::new(TestState::default());
        let (tx, rx) = mpsc::channel(2);
        let now = tokio::time::Instant::now();
        let valid = CanFrame::new(2, &[]).unwrap();
        tx.send(PendingTx {
            frame: CanFrame::new(1, &[]).unwrap(),
            deadline: now,
        })
        .await
        .unwrap();
        tx.send(PendingTx {
            frame: valid.clone(),
            deadline: now + Duration::from_secs(1),
        })
        .await
        .unwrap();
        drop(tx);
        assert!(
            forward_pipe_to_can(rx, test_driver(&state, None))
                .await
                .is_err()
        );
        assert_eq!(*state.sent.lock().unwrap(), [valid]);
    }

    #[tokio::test]
    async fn fatal_driver_failure_is_reported_and_server_is_released() {
        let name = format!("failure{}", std::process::id());
        let _lock = InstanceLock::acquire("pipe", &name).unwrap();
        let state = Arc::new(TestState {
            fail_read: true,
            ..Default::default()
        });
        let mut driver = test_driver(&state, None);
        for _ in 0..2 {
            let error = timeout(Duration::from_secs(3), serve(&name, &driver))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotConnected);
            assert!(Arc::get_mut(&mut driver).is_some());
        }
    }
}
