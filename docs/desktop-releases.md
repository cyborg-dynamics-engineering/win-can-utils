# Prepare a Cyder CAN Utils desktop release

## Build on demand

In GitHub, open **Actions → Prepare desktop release → Run workflow**.
Select the source branch and choose a delivery option. Ordinary pushes,
merges and tags do not build or publish releases.

| Delivery | Result |
| --- | --- |
| `artifacts` (default) | Download the three platform builds and `SHA256SUMS` from the completed run for 14 days. No signing key or release permission is needed. |
| `draft` | Also create a GitHub release draft from `main` with the six packages and checksums. |
| `signed-draft` | Also attach six detached Ed25519 signatures to the draft. This requires the Cyder signing key described below. |

| Target | Installer | Portable archive |
| --- | --- | --- |
| Windows x64 | `.msi` | `.zip` |
| macOS Apple Silicon | `.pkg` | `.tar.gz` |
| macOS Intel | `.pkg` | `.tar.gz` |

Each filename starts with `cyder-can-utils-<version>-<platform>`. Both formats
include `canserver`, `candump`, `cansend`, a quick start and licence files.
Extract the outer GitHub Actions ZIP before using the files inside it.
The Mac tar archive preserves executable permissions.

The jobs run the hardware-free Rust tests, build with the locked dependencies,
execute the tools from each portable archive, and install the native package
on a disposable runner. The Windows job also checks removal. No USB device is
needed. Run the [physical bus checks](gs-usb-validation.md) separately.

## Review and publish

1. Set a fresh stable version in the `cyder-can-utils` package manifest and
   update its `Cargo.lock` entry. The current cross-can handshake accepts
   `0.2.x`. Coordinate any protocol version change with cross-can before
   releasing. Merge the reviewed changes to `main`.
2. Select `draft` or `signed-draft`. Both use the `desktop-release` GitHub
   environment. Limit that environment to `main` and set reviewers as needed.
   Only the draft job has release write access. It rejects existing tags.
3. Check the source SHA in the run summary, verify the six SHA-256 hashes and
   test on the target machines. From a folder with all six files and the
   checksum file, run `shasum -a 256 -c SHA256SUMS` on macOS. In PowerShell,
   compare `Get-FileHash <file> -Algorithm SHA256` to the matching entry.
4. Review the generated notes and the seven assets (thirteen with signatures).
   Click **Publish release** when ready. The workflow stops at the draft.
   For a repeat build of the same version, use `artifacts` while reviewing
   the existing draft.

## Optional detached signatures

Use a dedicated Cyder Ed25519 key pair. Keep the private key outside the
checkout and separate from JacaPlan. On a trusted machine with OpenSSL 3,
create the key in a new private directory and record the public value.

```sh
umask 077
openssl genpkey -algorithm ED25519 -out cyder-release.pem
openssl pkey -in cyder-release.pem -pubout -outform DER | tail -c 32 | openssl base64 -A
```

Store the printed base64 public key in the GitHub Actions variable
`CYDER_RELEASE_PUBLIC_KEY` and the full PEM in the `desktop-release`
environment secret `CYDER_RELEASE_SIGNING_KEY`. Distribute the public key
to recipients through a trusted channel. A missing or mismatched key fails
the signed draft. Only the signing step receives the secret.

As in JacaPlan, each `.sig` contains a raw 64-byte signature over the asset
filename, a newline, the base64 SHA-256 digest and a final newline. Verify a
download with its original name, the trusted public key and OpenSSL 3.

```sh
file=cyder-can-utils-0.2.2-macos-aarch64.pkg
{ printf '302a300506032b6570032100' | xxd -r -p
  printf '%s' "$CYDER_RELEASE_PUBLIC_KEY" | openssl base64 -d -A
} > public.der
printf '%s\n%s\n' "$file" "$(openssl dgst -sha256 -binary "$file" | openssl base64 -A)" > message
openssl pkeyutl -verify -pubin -keyform DER -inkey public.der -rawin -in message -sigfile "$file.sig"
```

Detached signatures authenticate downloads. Windows Authenticode, Apple
Developer ID signing and notarization are separate steps outside this workflow.
Unsigned packages may trigger security warnings or be blocked by device policy.

## Build locally

Use stable Rust and Node.js 22 or later. The scripts use only built-in Node
modules. Windows requires the x64 MSVC toolchain, Windows SDK and WiX 3.14.1
with `WIX` set to the installation directory or `candle.exe` and `light.exe`
on PATH. macOS requires Xcode Command Line Tools.

```sh
cargo test --locked --package cyder-can-utils --all-targets
node --test scripts/desktop-release.test.mjs
node scripts/package-desktop.mjs
```

The default is the host architecture. Output goes to
`target/desktop/<platform>/`. To also build Intel packages on Apple Silicon,
install the `x86_64-apple-darwin` Rust target and run
`node scripts/package-desktop.mjs macos-x86_64`. Running the Intel smoke
checks on Apple Silicon requires Rosetta. Local packaging extracts and checks
the files without installing anything system-wide.

To generate checksums locally, copy the six matching assets into an empty
directory and run `node scripts/desktop-release.mjs <directory> checksums`.
