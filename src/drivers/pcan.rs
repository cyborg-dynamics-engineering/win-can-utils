use async_trait::async_trait;
use crosscan::can::CanFrame;
use tokio::sync::Mutex;

use libloading::Library;
use peak_can_sys::*;
use std::sync::OnceLock;

use crate::drivers::CanDriver;

type CanInitializeFn = unsafe extern "system" fn(WORD, WORD, BYTE, DWORD, WORD) -> DWORD;
type CanUninitializeFn = unsafe extern "system" fn(WORD) -> DWORD;
type CanWriteFn = unsafe extern "system" fn(WORD, *mut CANTPMsg) -> DWORD;
type CanReadFn = unsafe extern "system" fn(WORD, *mut CANTPMsg, *mut CANTPTimestamp) -> DWORD;

struct PcanApi {
    can_initialize: CanInitializeFn,
    can_uninitialize: CanUninitializeFn,
    can_write: CanWriteFn,
    can_read: CanReadFn,
}

static PCAN_API: OnceLock<Result<PcanApi, String>> = OnceLock::new();

fn load_pcan_api() -> Result<PcanApi, String> {
    unsafe {
        let lib = Library::new("PCANBasic.dll")
            .map_err(|e| format!("Failed to load PCANBasic.dll: {e}"))?;

        let can_initialize = *lib
            .get::<CanInitializeFn>(b"CAN_Initialize\0")
            .map_err(|e| format!("Failed to load CAN_Initialize: {e}"))?;
        let can_uninitialize = *lib
            .get::<CanUninitializeFn>(b"CAN_Uninitialize\0")
            .map_err(|e| format!("Failed to load CAN_Uninitialize: {e}"))?;
        let can_write = *lib
            .get::<CanWriteFn>(b"CAN_Write\0")
            .map_err(|e| format!("Failed to load CAN_Write: {e}"))?;
        let can_read = *lib
            .get::<CanReadFn>(b"CAN_Read\0")
            .map_err(|e| format!("Failed to load CAN_Read: {e}"))?;

        // Leak the library handle so the loaded symbols remain valid for the
        // remainder of the process. This avoids lifetime issues with the
        // dynamically loaded module while still allowing the rest of the
        // program to run when the DLL is absent.
        std::mem::forget(lib);

        Ok(PcanApi {
            can_initialize,
            can_uninitialize,
            can_write,
            can_read,
        })
    }
}

fn pcan_api() -> std::io::Result<&'static PcanApi> {
    match PCAN_API.get_or_init(load_pcan_api) {
        Ok(api) => Ok(api),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            err.clone(),
        )),
    }
}

/// PCAN-Basic driver backed by `PCANBasic.dll` (libpcanbasic).
pub struct PcanDriver {
    channel: WORD,
    configured_bitrate: Option<u32>,
    // PCAN calls are synchronous; keep a mutex to serialize access like the SLCAN driver does.
    io_lock: Mutex<()>,
}

impl PcanDriver {
    /// Open by channel string (e.g., "USBBUS1", "PCIBUS1", "LANBUS1").
    pub async fn open(channel_name: &str) -> std::io::Result<Self> {
        // Validate that the PCAN runtime is available before reporting success.
        pcan_api()?;

        let channel = parse_channel(channel_name).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Unknown PCAN channel")
        })?;
        Ok(Self {
            channel,
            configured_bitrate: None,
            io_lock: Mutex::new(()),
        })
    }
}

fn parse_channel(s: &str) -> Option<WORD> {
    let mut t = s.trim().to_ascii_uppercase();
    if let Some(rest) = t.strip_prefix("PCAN_") {
        t = rest.to_string();
    }
    let take_idx = |prefix: &str| -> Option<usize> {
        t.strip_prefix(prefix).and_then(|n| n.parse::<usize>().ok())
    };

    if let Some(i) = take_idx("USBBUS") {
        if (1..=16).contains(&i) {
            // Constants are PEAK_USBBUS1..PEAK_USBBUS16
            let base = PEAK_USBBUS1 as u16;
            return Some((base + (i as u16 - 1)) as WORD);
        }
    }
    if let Some(i) = take_idx("PCIBUS") {
        if (1..=16).contains(&i) {
            let base = PEAK_PCIBUS1 as u16;
            return Some((base + (i as u16 - 1)) as WORD);
        }
    }
    if let Some(i) = take_idx("LANBUS") {
        if (1..=16).contains(&i) {
            let base = PEAK_LANBUS1 as u16;
            return Some((base + (i as u16 - 1)) as WORD);
        }
    }
    None
}

fn map_bitrate_to_const(bps: u32) -> Option<WORD> {
    Some(match bps {
        5_000 => PEAK_BAUD_5K,
        10_000 => PEAK_BAUD_10K,
        20_000 => PEAK_BAUD_20K,
        33_333 => PEAK_BAUD_33K,
        47_619 => PEAK_BAUD_47K,
        50_000 => PEAK_BAUD_50K,
        83_333 => PEAK_BAUD_83K,
        95_238 => PEAK_BAUD_95K,
        100_000 => PEAK_BAUD_100K,
        125_000 => PEAK_BAUD_125K,
        250_000 => PEAK_BAUD_250K,
        500_000 => PEAK_BAUD_500K,
        800_000 => PEAK_BAUD_800K,
        1_000_000 => PEAK_BAUD_1M,
        _ => return None,
    } as WORD)
}

#[async_trait]
impl CanDriver for PcanDriver {
    async fn enable_timestamp(&mut self) -> std::io::Result<()> {
        // PCAN-Basic always provides timestamps via CAN_Read’s third parameter; no switch needed.
        Ok(())
    }

    async fn set_bitrate(&mut self, bitrate: u32) -> std::io::Result<()> {
        let _btr_const = map_bitrate_to_const(bitrate).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Unsupported CAN bitrate: {}", bitrate),
            )
        })?;
        self.configured_bitrate = Some(bitrate);

        // Defer actual hardware init to open_channel(), same as the SLCAN pattern.
        // We just remember the requested bitrate here; CAN_Initialize uses it later.
        Ok(())
    }

    async fn open_channel(&mut self) -> std::io::Result<()> {
        let _g = self.io_lock.lock().await;
        let api = pcan_api()?;
        let btr_const = self
            .configured_bitrate
            .and_then(map_bitrate_to_const)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "Bitrate not set"))?;

        // For plug-and-play hardware (USB/PCI/LAN), HwType/IOPort/Interrupt are zero.
        let status = unsafe { (api.can_initialize)(self.channel, btr_const, 0u8, 0u32, 0u16) };
        if status != PEAK_ERROR_OK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("CAN_Initialize failed: 0x{:08X}", status),
            ));
        }
        Ok(())
    }

    async fn send_frame(&self, frame: &CanFrame) -> std::io::Result<()> {
        let _g = self.io_lock.lock().await;
        let api = pcan_api()?;

        if frame.is_error() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "PCAN cannot transmit this frame type",
            ));
        }
        // Build CANTPMsg (8-byte classic CAN).
        let mut msg = tagCANTPMsg {
            ID: frame.id(),
            MSGTYPE: if frame.is_extended() {
                PEAK_MESSAGE_EXTENDED as u8
            } else {
                PEAK_MESSAGE_STANDARD as u8
            },
            LEN: frame.dlc() as u8,
            DATA: [0u8; 8],
        };
        if frame.is_rtr() {
            msg.MSGTYPE |= PEAK_MESSAGE_RTR as u8;
        } else {
            msg.DATA[..frame.dlc()].copy_from_slice(frame.data());
        }

        let mut msg_alias: CANTPMsg = msg; // function takes alias pointer
        let status = unsafe { (api.can_write)(self.channel, &mut msg_alias as *mut CANTPMsg) };
        if status != PEAK_ERROR_OK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("CAN_Write failed: 0x{:08X}", status),
            ));
        }
        Ok(())
    }

    async fn read_frames(&self) -> std::io::Result<Vec<CanFrame>> {
        let _g = self.io_lock.lock().await;
        let api = pcan_api()?;
        let mut frames = Vec::new();

        for _ in 0..1024 {
            // Prepare output buffers for CAN_Read
            let mut msg: CANTPMsg = tagCANTPMsg {
                ID: 0,
                MSGTYPE: 0,
                LEN: 0,
                DATA: [0u8; 8],
            };
            let mut ts: CANTPTimestamp = tagCANTPTimestamp {
                millis: 0,
                millis_overflow: 0,
                micros: 0,
            };

            let status = unsafe {
                (api.can_read)(
                    self.channel,
                    &mut msg as *mut CANTPMsg,
                    &mut ts as *mut CANTPTimestamp,
                )
            };
            if status == PEAK_ERROR_QRCVEMPTY {
                break; // no more frames in RX queue
            }
            if status != PEAK_ERROR_OK {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("CAN_Read failed: 0x{:08X}", status),
                ));
            }

            let flags = u32::from(msg.MSGTYPE);
            let extended = flags & PEAK_MESSAGE_EXTENDED != 0;
            let remote = flags & PEAK_MESSAGE_RTR != 0;
            let dlc = usize::from(msg.LEN);
            if dlc > 8
                || flags
                    & (PEAK_MESSAGE_FD
                        | PEAK_MESSAGE_BRS
                        | PEAK_MESSAGE_ESI
                        | PEAK_MESSAGE_ERRFRAME
                        | PEAK_MESSAGE_STATUS)
                    != 0
            {
                log::warn!("Ignoring non-classic PCAN record, flags={flags:#x}, DLC={dlc}");
                continue;
            }
            let mut frame = if remote {
                CanFrame::new_remote(msg.ID, dlc, extended)
            } else if extended {
                CanFrame::new_eff(msg.ID, &msg.DATA[..dlc])
            } else {
                CanFrame::new(msg.ID, &msg.DATA[..dlc])
            }
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

            // Timestamp: ((millis_overflow << 32) | millis) * 1000 + micros
            let ts_us = (((ts.millis_overflow as u64) << 32) | (ts.millis as u64)) * 1000
                + (ts.micros as u64);
            frame.set_timestamp(Some(ts_us));

            frames.push(frame);
        }

        Ok(frames)
    }

    async fn close_channel(&mut self) -> std::io::Result<()> {
        let _g = self.io_lock.lock().await;
        let api = pcan_api()?;
        let status = unsafe { (api.can_uninitialize)(self.channel) };
        if status != PEAK_ERROR_OK {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("CAN_Uninitialize failed: 0x{:08X}", status),
            ));
        }
        Ok(())
    }

    async fn get_bitrate(&self) -> Option<u32> {
        self.configured_bitrate
    }
}
