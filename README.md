# Cyder CAN Utils

Cyder CAN Utils provides a Windows and macOS equivalent of [can-utils](https://github.com/linux-can/can-utils), offering command-line tools to interact with CAN devices via USB-to-CAN adapters.

Currently supported adapters include:
- **CANable adapters** (best tested with the [DSD Tech SH-C30A](https://www.deshide.com/product-details_SH-C30A.html))  
- **PCAN adapters** (Windows only)

> **⚠️ Note:** If this project interests you, check out our related project [CyderVis](https://github.com/cyborg-dynamics-engineering/cyder-vis) for CAN data visualization.

## Table of Contents
- [Cyder CAN Utils](#cyder-can-utils)
  - [Installation](#installation)
  - [PCAN-Basic Dependency](#pcan-basic-dependency)
  - [Usage](#usage)
    - [CAN Server](#can-server)
    - [CAN Dump](#can-dump)
    - [CAN Send](#can-send)
  - [Canable Firmware Installation](#canable-firmware-installation)
  - [Installing WinUSB Driver for Canable Devices](#installing-winusb-driver-for-canable-devices)
  - [License](#license)
  - [Developers](#developers)
    - [Contribution](#contribution)
    - [Install from Source (Cargo)](#install-from-source-cargo)
    - [Desktop builds and releases](#desktop-builds-and-releases)

## Installation

Choose an installer or portable archive from
[Releases](https://github.com/cyborg-dynamics-engineering/cyder-can-utils/releases).
Each includes `canserver`, `candump` and `cansend`. Verify the download against
`SHA256SUMS` and close running copies before upgrading.

| Computer | Installer | Portable archive |
| --- | --- | --- |
| Windows x64 | `windows-x86_64.msi` | `windows-x86_64.zip` |
| Mac with Apple Silicon | `macos-aarch64.pkg` | `macos-aarch64.tar.gz` |
| Mac with Intel | `macos-x86_64.pkg` | `macos-x86_64.tar.gz` |

Filenames start with `cyder-can-utils-<version>-`. For portable use, extract
the whole archive and prefix commands with `./` in Terminal or `.\` in
PowerShell. You can also [build from source](#install-from-source-cargo).

### Windows

Run the MSI as an administrator. Leave **Add commands to PATH** selected
to use the tools from a new terminal. The default binary directory is
`C:\Program Files\Cyder CAN Utils\bin`. Remove the tools via **Installed apps**.
For PEAK adapters, [install PCAN-Basic](#pcan-basic-dependency) separately.
If you kept the DLL beside the old executables, move it to the new directory.

### macOS

Open the PKG for your chip and follow the prompts. The installer places
the tools in `/Library/CyderCANUtils/bin` and adds a login path in
`/etc/paths.d/cyder-can-utils`. Open a new Terminal window and run

```sh
canserver --version
canserver gsusb --list-adapters
```

The gs_usb driver builds with bundled libusb on Apple Silicon and Intel Macs;
no Homebrew libusb, WinUSB driver, Zadig, or PCAN DLL is needed. SH-C30A and
SH-C31A adapters must expose compatible gs_usb/candleLight firmware to use
`gsusb`. If the adapter instead appears as `/dev/cu.usbmodem...`, use `slcan`
with its serial device path. A device in DFU/bootloader mode cannot carry CAN
traffic; set its boot switch to Off and reconnect it.

List both adapters, then use the IDs or unique serials from that output:

```sh
# Terminal 1 (replace FIRST_ID with an actual listed ID)
canserver gsusb --device FIRST_ID --name can0 --bitrate 500000
# Terminal 2
canserver gsusb --device SECOND_ID --name can1 --bitrate 500000
# Terminal 3
candump can1
# Terminal 4, on an isolated, connected and terminated CAN test bus
cansend can0 123#11223344
```

Use the bitrate of your CAN bus on both servers. For serial firmware:

```sh
canserver slcan --channel /dev/cu.usbmodemXXXX --name can0 --bitrate 500000
```

On macOS the tools use Unix sockets in `/tmp/win-can-utils-<uid>/`; clients
and servers must run as the same user. IPC names are case insensitive and
allow 1–40 ASCII letters, digits, underscores and hyphens. Channel and adapter
reservations prevent competing servers; after a crash, stale sockets are
replaced when the channel is reopened. Windows continues to use named pipes.
The socket directory keeps its original name for compatibility. PCAN is currently Windows only.

Rust clients can open the same channel with
[cross-can](https://github.com/cyborg-dynamics-engineering/cross-can)
using `crosscan::CyderCanMac` on macOS or `crosscan::CyderCanWindows` on Windows.
On Linux, `crosscan::CyderCanLinux` uses SocketCAN directly.

If `--list-adapters` is empty, check System Information → USB. Reconnect the
adapters directly or try a different hub/cable if macOS cannot see them.
For development, `cargo test --all-targets` includes hardware-free Unix IPC
tests. Physical bus tests remain opt-in; see [gs_usb validation](docs/gs-usb-validation.md).

## PCAN-Basic Dependency

PEAK-System CAN adapters require the [PCAN-Basic API](https://www.peak-system.com/PCAN-Basic.239.0.html?&L=1) runtime library.  
Other adapters do not require this dependency.  

**To install:**

1. Download the latest PCAN-Basic package from PEAK-System.  
2. Accept the End User License Agreement (EULA).  
   - Installing or using `PCANBasic.dll` implies acceptance of the terms.  
3. Extract `PCANBasic.dll` and place it in:  
   - The same directory as the Cyder CAN Utils executables, **or**
   - Any directory included in your system `PATH`.  
4. Restart Cyder CAN Utils processes to ensure the DLL is loaded.

> **Disclaimer:** Cyder CAN Utils is not affiliated with or endorsed by PEAK-System Technik GmbH. Ensure compliance with their license terms.

## Usage

### CAN Server
Opens a CAN connection to a USB-to-CAN adapter and exposes it via a Windows [pipe](https://learn.microsoft.com/en-us/windows/win32/ipc/pipes) or a macOS Unix socket.
The interface can be auto-detected or specified manually. **Bitrate usually must be specified** unless supported auto-detect exists.

```
Usage: canserver <driver> [--channel <channel> --bitrate <bitrate>]
Example: canserver gsusb --bitrate 1000000
```

Supported drivers:
- `gsusb` → CANable / candleLight adapters (gs_usb protocol)  
- `slcan` → Serial-line CAN adapters  
- `pcan` → PEAK PCAN-USB/PCI/LAN adapters (requires [PCAN-Basic Dependency](#pcan-basic-dependency))  

For gs_usb, `canserver gsusb --list-adapters` lists connected adapters, including
ones that are busy, inaccessible, or have an unsupported USB driver. Starting
with `canserver gsusb --bitrate 1000000` opens the sole available adapter when
only one is connected. When several are connected, it displays the list and
prompts for an available adapter. Scripts with multiple adapters must specify `--device`, `--serial` or `--index`.

Run a separate server for each adapter, with independent IPC names:

```powershell
canserver gsusb --list-adapters
canserver gsusb --device 003:014/0 --name can0 --bitrate 1000000
# In another terminal:
canserver gsusb --device 003:015/0 --name can1 --bitrate 1000000
```

Use the IDs from your own list. USB addresses and list positions can change
after reconnection. Choose exactly one selector.

- `--serial 000123` selects a serial number, preserving leading zeros. Prefer
  this in scripts when each adapter has a unique serial.
- `--index 1` selects the first entry shown by `--list-adapters`, including
  unavailable entries in the numbering. An unavailable selection fails.
- `--device 003:014/0` selects a USB location. A unique serial or product name
  also works, optionally followed by `/interface`. Multiple matching available
  interfaces produce an error. Numeric identifiers are no longer zero-based
  indices. Replace an old index of `0` with `--index 1`.

When `--name` is omitted, servers reserve the next free `canN` atomically.
Another server cannot claim the same adapter interface or IPC name. Each selected
USB interface must expose gs_usb bulk endpoints; a DFU interface is not a CAN
interface. Legacy `--channel` selectors remain supported.

The gs_usb receive path keeps 64 asynchronous USB reads queued. USB completion
wakes the receiver immediately; an idle `canserver` waits for a frame notification
while the transmit task remains available. It does
not add a sleep between CAN frames. Completed reads are parsed in submission order
to preserve frame fragments and hardware timestamps.

#### Sharing a channel

On Windows and macOS, start one `canserver` per adapter. Multiple programs
can read and write the same channel at once. For example, run `candump can0`
in two terminals while another application sends through `can0`. Each reader
receives the full live stream from the adapter in order. Frames received
without readers are discarded. Connecting does not replay past traffic.

Each reader has a 4,096-frame queue. If it fills, the server logs the overflow
and closes that reader's connection. Reconnect to resume live reception.
Other readers and writers continue independently. The server handles up to
128 active connections per direction, with a duplex client using one of each.

Writers share a bounded transmit queue. Frames from one writer keep their
order, while frames from different writers can interleave. A full queue
applies backpressure to writers. Sending does not generate a local echo.
The server starts a two-second deadline when it reads the first bytes of a
frame. It discards expired queue entries and closes stalled partial writers.
An IPC write alone cannot confirm transmission on the physical bus.

The tools and current async cross-can clients check for an available slot before
use. A full server returns a busy error. Older clients retain their frame format
and are disconnected on overload. Channel names are case-insensitive, with
hyphens and underscores distinct. Upgrade both sides for Windows names containing
hyphens or any channel ending in `_config`. These previously risked collisions.

The readiness message appears after all endpoints bind. Fatal driver and listener
failures close the server with a nonzero status. `candump` also exits nonzero
if an established stream disconnects. Reopen the channel after investigating
the failure. A gap in recorded traffic is possible during reconnection.

#### USB transmit behavior

Transmits queue up to ten asynchronous USB writes in submission order. A credit
returns only after both USB completion and its firmware echo. `send_frame`
acknowledges queue admission; later USB failures stop the worker and surface
through receive or subsequent send operations. CAN mode changes drain earlier
USB writes, and dropping a driver cancels and retires its pending transfers.
FD-capable adapters use compact receive records for classic CAN. Classic transmit
records use 20 bytes, with a 76-byte compatibility quirk for the tested factory
SH-C31x firmware. The Windows USB backend is patched locally to claim only the selected
interface; see [the vendor notes](vendor/libusb1-sys/LOCAL_CHANGES.md).
Hardware measurements and a reproducible load test are documented in
[gs_usb validation](docs/gs-usb-validation.md).

### CAN Dump
Displays real-time CAN traffic from an open CAN pipe. 
```
Usage: candump <port>
Example: candump can0
```
⚠️ Requires an active CAN server instance for the target port.

### CAN Send
Sends the given CAN frame to an open CAN pipe.
```
Usage: cansend <port> <ID#DATA>
Example: cansend COM5 055#00
```
⚠️ Requires an active CAN server instance for the target port.

## Canable Firmware Installation

Some Canable devices may not ship with the correct firmware.  
We provide a flashing tool for devices using the **STM32F072 microcontroller** (e.g., the [DSD Tech SH-C30A](https://www.deshide.com/product-details_SH-C30A.html)).  

- **Our Tool:** https://cyborg-dynamics-engineering.github.io/canable-flasher/
  - Installs **canable-fw v2.0**, the latest candleLight firmware  
  - Works only with **STM32F072-based devices**  

- **Alternate Tool:** [Canable Updater](https://canable.io/updater/)  
  - Wider device compatibility  
  - Exact firmware build is **uncertain**  

⚠️ Both tools rely on **WebDFU**, which is supported only in **Google Chrome**.

### Flashing Steps
1. Unplug the adapter from your PC.  
2. Toggle the **boot switch to `On`** (see picture).  

   <img src="https://github.com/user-attachments/assets/154c4837-61d0-402f-9a38-76f50d5a5f81" width="200">

3. Plug the adapter back in.  
4. Open the [Canable Flasher](https://cyborg-dynamics-engineering.github.io/canable-flasher/) and flash the firmware.  
   - If the device does not appear, see [Installing WinUSB Driver](#installing-winusb-driver-for-canable-devices).  
5. Wait for the flash to complete. (Ignore non-critical error messages.)  
6. Set the boot switch back to **`Off`**.  
7. Unplug and reconnect the adapter.  
8. Test by starting a `can_server` session to verify success.  

## Installing WinUSB Driver for Canable Devices

Canable devices on Windows use the **WinUSB driver**.  
This may need to be installed manually, especially when in bootloader mode.

### Steps

1. Open **Device Manager**  
   - Press **Win+R**, type `devmgmt.msc`, and press **Enter**.  

2. Locate the device  
   - If missing a driver, it will appear under **Other devices**.  

   ![Device Manager - Other Devices](https://github.com/user-attachments/assets/a7f27467-ffa5-4740-ac4f-305da9a87bde)

3. Install WinUSB  
   - Right-click device → **Update Driver**  
   - Choose:  
     `Browse my computer → Let me pick → Universal Serial Bus devices → WinUsb Device → Next`  

   ![Update Driver - WinUSB Selection](https://github.com/user-attachments/assets/74af6acf-31b7-42fa-9852-2f720b5f36ce)

4. Verify installation  
   - The device should now appear under **Universal Serial Bus devices**.

## License

Cyder CAN Utils is dual-licensed under:
- [Apache License 2.0](http://www.apache.org/licenses/LICENSE-2.0)  
- [MIT License](http://opensource.org/licenses/MIT)  

You may choose either license.

Vendored dependencies retain their own licenses. In particular, the bundled
libusb source is covered by [LGPL 2.1](vendor/libusb1-sys/libusb/COPYING).

## Developers

### Contribution
By submitting a contribution, you agree it will be dual-licensed under the same terms (Apache 2.0 and MIT), without additional restrictions.

### Install from Source (Cargo)
```
cd cyder-can-utils
cargo install --locked --path .
```

### Desktop builds and releases

Use **Actions → Prepare desktop release → Run workflow** for downloadable
packages or a draft release. Publishing requires a separate manual step.
For prerequisites, verification, signing and local builds, see the
[desktop release guide](docs/desktop-releases.md).
