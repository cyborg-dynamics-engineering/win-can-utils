# Local cross-can compatibility patch

Based on Cyborg-Dynamics-Engineering/cross-can commit `850a96d`, version 0.1.1.
The desktop tools retain the synchronous `CanInterface::open` API from that
revision. Their asynchronous `connect_reader` and `connect_writer` methods
negotiate connection admission with newer servers.

Keep `src/can.rs` and `src/local.rs` in sync with the sibling cross-can
checkout. These files define validated frame decoding, local endpoint names,
connection admission and cancellation-safe reads for Windows and macOS.
The wire layout for legacy traffic is unchanged.

Upstream MIT and Apache-2.0 licenses are included.
