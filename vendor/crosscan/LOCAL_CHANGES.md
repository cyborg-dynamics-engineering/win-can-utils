# Local cross-can compatibility patch

Vendored from Cyborg-Dynamics-Engineering/cross-can commit `850a96d`
(the revision previously pinned in the root Cargo.toml), version 0.1.1.

Removed the explicit macOS `compile_error!` in `src/lib.rs` so its shared
CanFrame type and CanInterface trait can build on macOS. Windows and Linux
implementations and frame serialization are unchanged. Unix socket client
support for these utilities lives in the root crate at `src/ipc.rs`.

Upstream MIT and Apache-2.0 licenses are included.
