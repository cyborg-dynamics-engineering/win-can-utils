//! Opt-in validation on two connected, isolated CAN adapters.
use crosscan::can::CanFrame;
use std::{io, time::Duration};
use win_can_utils::{CanDriver, GsUsbDriver};

async fn reopen(identifier: &str) -> io::Result<GsUsbDriver> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match GsUsbDriver::open(identifier).await {
            Ok(driver) => return Ok(driver),
            Err(error) if tokio::time::Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

async fn start_pair(first: &str, second: &str) -> io::Result<(GsUsbDriver, GsUsbDriver)> {
    let mut a = reopen(first).await?;
    let mut b = reopen(second).await?;
    for driver in [&mut a, &mut b] {
        driver.set_bitrate(1_000_000).await?;
        driver.enable_timestamp().await?;
        driver.open_channel().await?;
    }
    Ok((a, b))
}

async fn check_delivery(
    tx: &GsUsbDriver,
    rx: &GsUsbDriver,
    id: u32,
    payload: [u8; 2],
) -> io::Result<()> {
    // Submit exactly once. Only the peer's receive queue proves delivery.
    tx.send_frame(&CanFrame::new(id, &payload).unwrap()).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        let frames = rx.read_frames().await?;
        if let Some(frame) = frames.first() {
            assert_eq!(frames.len(), 1, "unexpected extra traffic");
            assert!(!frame.is_extended() && !frame.is_error() && !frame.is_rtr());
            assert_eq!(frame.id(), id);
            assert_eq!(frame.data(), payload);
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "missing ID {id:#x}, cycle {}, frame {}",
                    payload[0], payload[1]
                ),
            ));
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test]
#[ignore = "Requires GSUSB_TEST_A and GSUSB_TEST_B on an isolated, wired CAN bus"]
async fn first_frame_and_queued_transmit_close_drop_and_reopen() -> io::Result<()> {
    let first =
        std::env::var("GSUSB_TEST_A").expect("Set GSUSB_TEST_A to the first adapter selector");
    let second =
        std::env::var("GSUSB_TEST_B").expect("Set GSUSB_TEST_B to the second adapter selector");
    assert_ne!(first, second);

    // Exercise odd and even transfer counts across fresh USB claims. Do this
    // before intentionally dropping queued writes, without a warm-up frame.
    for cycle in 0..6u8 {
        let (mut a, mut b) = start_pair(&first, &second).await?;
        for sequence in 0..(3 - cycle % 2) {
            check_delivery(&a, &b, 0x520, [cycle, sequence]).await?;
            check_delivery(&b, &a, 0x521, [cycle, sequence]).await?;
        }
        a.close_channel().await?;
        b.close_channel().await?;
    }

    for cycle in 0..6u32 {
        let (mut a, b) = start_pair(&first, &second).await?;
        // Queue a burst, then close or drop without awaiting individual writes.
        // Loss is intentional here; the separate load test checks delivery.
        for sequence in 0..10u32 {
            a.send_frame(&CanFrame::new(0x5a1, &(cycle * 10 + sequence).to_le_bytes()).unwrap())
                .await?;
        }
        if cycle % 2 == 0 {
            a.close_channel().await?;
            a.open_channel().await?;
            a.send_frame(&CanFrame::new(0x5a1, &[0]).unwrap()).await?;
        }
        drop(a);
        drop(b);
    }
    // A successful reopen confirms that previous worker threads and their
    // transfer-owned handles released both interface reservations.
    let mut a = reopen(&first).await?;
    let mut b = reopen(&second).await?;
    a.close_channel().await?;
    b.close_channel().await?;
    Ok(())
}
