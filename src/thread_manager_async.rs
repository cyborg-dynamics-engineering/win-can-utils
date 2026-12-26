//! One listener per direction, with isolated state for each client.
use crosscan::can::CanFrame;
use crosscan::local::{ACCEPTED, BUSY};
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, timeout_at};

#[cfg(windows)]
mod windows;
#[cfg(unix)]
use crate::unix::Listener;
#[cfg(unix)]
use tokio::net::UnixStream as Connection;
#[cfg(windows)]
use windows::{Connection, Listener};

// Bound the number of tasks, decoders and queues even with idle clients.
const MAX_CLIENTS: usize = 128;
const READER_CAPACITY: usize = 4096;

const TX_TIMEOUT: Duration = Duration::from_secs(2);

/// The deadline starts at the first bytes of a frame, including time spent
/// waiting for a queue slot and earlier transmissions.
pub struct PendingTx {
    pub frame: CanFrame,
    pub deadline: Instant,
}

// Legacy connections carry only frame bytes. Modern clients opt into a
// separate endpoint so admission cannot be mistaken for part of a frame.
struct Listeners {
    legacy: Listener,
    checked: Option<Listener>,
}

impl Listeners {
    fn bind(name: &str, direction: &str, checked: bool) -> io::Result<Self> {
        Ok(Self {
            legacy: Listener::bind(name, direction)?,
            checked: checked
                .then(|| Listener::bind(name, &format!("checked_{direction}")))
                .transpose()?,
        })
    }

    async fn accept(&mut self) -> io::Result<(Connection, bool)> {
        if let Some(checked) = &mut self.checked {
            tokio::select! {
                result = self.legacy.accept() => Ok((result?, false)),
                result = checked.accept() => Ok((result?, true)),
            }
        } else {
            Ok((self.legacy.accept().await?, false))
        }
    }
}

// Keep accepting at capacity. Letting excess writers sit in the OS backlog
// could execute a stale command when an unrelated client later disconnects.
async fn reject(mut client: Connection, checked: bool) {
    if checked {
        let _ = tokio::time::timeout(Duration::from_millis(100), client.write_u8(BUSY)).await;
    }
}

async fn serve_clients<F, Fut>(mut listeners: Listeners, handle: F) -> io::Result<()>
where
    F: Fn(Connection) -> Fut + Clone + Send + 'static,
    Fut: Future<Output = io::Result<()>> + Send + 'static,
{
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            result = clients.join_next(), if !clients.is_empty() => report_completion(result),
            connection = listeners.accept() => {
                let (mut client, checked) = connection?;
                if clients.len() >= MAX_CLIENTS {
                    reject(client, checked).await;
                    continue;
                }
                let handle = handle.clone();
                clients.spawn(async move {
                    if checked { client.write_u8(ACCEPTED).await?; }
                    handle(client).await
                });
            }
        }
    }
}

// A client error must never take down the listener or its other clients.
fn report_completion(result: Option<Result<io::Result<()>, tokio::task::JoinError>>) {
    match result {
        Some(Ok(Err(e))) if e.kind() == io::ErrorKind::InvalidData => {
            eprintln!("Invalid IPC message: {e}")
        }
        Some(Ok(Err(e))) => log::debug!("IPC client disconnected: {e}"),
        Some(Err(e)) if e.is_panic() => eprintln!("IPC client task panicked: {e}"),
        _ => {}
    }
}

/// Decode each writer separately and serialize complete frames through the
/// bounded channel consumed by the single CAN transmit task.
pub async fn start_ipc_reader(channel_name: String, tx: Sender<CanFrame>) -> io::Result<()> {
    run_reader(Listeners::bind(&channel_name, "in", false)?, tx, |msg| {
        msg.frame
    })
    .await
}

async fn run_reader<T: Send + 'static>(
    listeners: Listeners,
    tx: Sender<T>,
    convert: fn(PendingTx) -> T,
) -> io::Result<()> {
    let sender = tx.clone();
    tokio::select! {
        _ = tx.closed() => Ok(()),
        result = serve_clients(listeners, move |client| receive_frames(client, sender.clone(), convert)) => result,
    }
}

async fn receive_frames<T>(
    mut client: Connection,
    tx: Sender<T>,
    convert: fn(PendingTx) -> T,
) -> io::Result<()> {
    let mut decoder = IpcFrameDecoder::default();
    let mut bytes = [0; 4096];
    let mut partial_deadline = None;
    loop {
        let n = match partial_deadline {
            Some(deadline) => timeout_at(deadline, client.read(&mut bytes)).await??,
            None => client.read(&mut bytes).await?,
        };
        if n == 0 {
            return if decoder.buffer.is_empty() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Truncated CAN frame",
                ))
            };
        }
        let deadline = Instant::now() + TX_TIMEOUT;
        decoder.buffer.extend_from_slice(&bytes[..n]);
        while let Some(frame) = decoder.next()? {
            let expires = partial_deadline.take().unwrap_or(deadline);
            if Instant::now() >= expires {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let request = convert(PendingTx {
                frame,
                deadline: expires,
            });
            if timeout_at(expires, tx.send(request)).await?.is_err() {
                return Ok(());
            }
        }
        if !decoder.buffer.is_empty() {
            partial_deadline.get_or_insert(deadline);
        }
    }
}

/// Decode the existing bincode-frame + newline protocol across arbitrary pipe
/// read boundaries. Binary CAN data can itself contain newline bytes.
#[derive(Default)]
struct IpcFrameDecoder {
    buffer: Vec<u8>,
    cursor: usize,
}

impl IpcFrameDecoder {
    fn next(&mut self) -> io::Result<Option<CanFrame>> {
        let bytes = &self.buffer[self.cursor..];
        if !bytes.is_empty() {
            match bincode::serde::decode_from_slice::<CanFrame, _>(
                bytes,
                bincode::config::standard(),
            ) {
                Ok((frame, used)) if used < bytes.len() => {
                    if bytes[used] != b'\n' || frame.is_error() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Invalid transmit frame or delimiter",
                        ));
                    }
                    self.cursor += used + 1;
                    return Ok(Some(frame));
                }
                Ok(_) => {} // Only the delimiter is missing.
                Err(bincode::error::DecodeError::UnexpectedEnd { .. }) if bytes.len() <= 256 => {}
                Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e)),
            }
        }
        // Compact at most once per read, retaining a split record.
        self.buffer.drain(..self.cursor);
        self.cursor = 0;
        Ok(None)
    }

    #[cfg(test)]
    fn push(&mut self, bytes: &[u8]) -> io::Result<Vec<CanFrame>> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some(frame) = self.next()? {
            frames.push(frame);
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(frame: &CanFrame) -> Vec<u8> {
        let mut bytes = bincode::serde::encode_to_vec(frame, bincode::config::standard()).unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn malformed_wire_frames_cannot_enter_tx_queue() {
        let good = CanFrame::new(0x123, &[1, 2]).unwrap();
        for (id, dlc, extended, rtr, error) in [
            (0x923u32, 2usize, false, false, false),
            (0x20000000, 2, true, false, false),
            (1, 9, false, false, false),
            (1, 0, false, true, true),
            (1, 0, false, false, true),
        ] {
            let mut data = encode(&good);
            let invalid = (id, [0u8; 8], dlc, extended, rtr, error, None::<u64>);
            data.extend(
                bincode::serde::encode_to_vec(invalid, bincode::config::standard()).unwrap(),
            );
            data.push(b'\n');
            let mut decoder = IpcFrameDecoder {
                buffer: data,
                cursor: 0,
            };
            assert_eq!(decoder.next().unwrap(), Some(good.clone()));
            assert_eq!(
                decoder.next().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn coalesced_pipe_messages_preserve_all_frames() {
        let expected: Vec<_> = (0..4096u32)
            .map(|seq| CanFrame::new(0x123, &seq.to_le_bytes()).unwrap())
            .collect();
        let bytes: Vec<_> = expected.iter().flat_map(encode).collect();
        assert_eq!(IpcFrameDecoder::default().push(&bytes).unwrap(), expected);
    }

    #[test]
    fn split_messages_and_binary_newlines_are_preserved() {
        let expected = vec![
            CanFrame::new(0x123, &[10, 0, 10, 255]).unwrap(),
            CanFrame::new_remote(0x456, 8, false).unwrap(),
        ];
        let bytes: Vec<_> = expected.iter().flat_map(encode).collect();
        let mut decoder = IpcFrameDecoder::default();
        let actual: Vec<_> = bytes
            .into_iter()
            .flat_map(|byte| decoder.push(&[byte]).unwrap())
            .collect();
        assert_eq!(actual, expected);
        assert!(decoder.buffer.is_empty());
    }
}

struct Subscriber {
    queue: Sender<Arc<Vec<u8>>>,
    task: AbortHandle,
}

fn publish(subscribers: &mut Vec<Subscriber>, msg: Vec<u8>) {
    if subscribers.is_empty() {
        return; // Live stream: never replay old bus traffic to a new reader.
    }
    let msg = Arc::new(msg);
    subscribers.retain(|client| match client.queue.try_send(msg.clone()) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Closed(_)) => false,
        Err(mpsc::error::TrySendError::Full(_)) => {
            // The wire format has no gap marker. Fail visibly instead of
            // silently skipping frames or waiting for this reader's socket.
            eprintln!(
                "Disconnecting slow CAN reader {}: receive queue full",
                client.task.id()
            );
            client.task.abort();
            false
        }
    });
}

// On Windows, dropping a pipe can leave an overlapped write waiting on a
// stalled reader. Explicitly disconnect on cancellation to release it.
struct Output(Connection);

#[cfg(windows)]
impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.0.disconnect();
    }
}

async fn send_frames(
    mut client: Output,
    mut queue: Receiver<Arc<Vec<u8>>>,
    checked: bool,
) -> io::Result<()> {
    if checked {
        client.0.write_u8(ACCEPTED).await?;
    }
    loop {
        tokio::select! {
            // This endpoint is output-only. Detect a closed peer even on an idle bus.
            _ = client.0.read_u8() => return Ok(()),
            msg = queue.recv() => match msg {
                Some(bytes) => client.0.write_all(&bytes).await?,
                None => return Ok(()),
            }
        }
    }
}

/// Fan out already-framed CAN data without blocking on individual readers.
pub async fn start_ipc_writer(channel_name: String, rx: Receiver<Vec<u8>>) -> io::Result<()> {
    run_writer(Listeners::bind(&channel_name, "out", false)?, rx).await
}

async fn run_writer(mut listeners: Listeners, mut rx: Receiver<Vec<u8>>) -> io::Result<()> {
    let mut clients = JoinSet::new();
    let mut subscribers = Vec::<Subscriber>::new();
    let mut accepted = 0;
    loop {
        // Prefer pending subscriptions before a new frame, but do not let
        // connection churn (including refused connections) starve the bus.
        if accepted == 8 {
            accepted = 0;
            match rx.try_recv() {
                Ok(msg) => publish(&mut subscribers, msg),
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::error::TryRecvError::Empty) => {}
            }
        }
        tokio::select! {
            biased;
            result = clients.join_next(), if !clients.is_empty() => {
                report_completion(result);
                subscribers.retain(|client| !client.queue.is_closed());
            }
            connection = listeners.accept() => {
                let (client, checked) = connection?;
                accepted += 1;
                if clients.len() >= MAX_CLIENTS {
                    reject(client, checked).await;
                    continue;
                }
                let client = Output(client);
                let (queue, messages) = mpsc::channel(READER_CAPACITY);
                let task = clients.spawn(send_frames(client, messages, checked));
                subscribers.push(Subscriber { queue, task });
            }
            msg = rx.recv() => match msg {
                Some(msg) => {
                    accepted = 0;
                    publish(&mut subscribers, msg);
                }
                None => return Ok(()),
            }
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct CanServerConfig {
    pub bitrate: Option<u32>,
    pub version: String,
}

pub async fn start_ipc_config_handler(
    channel_name: String,
    config: CanServerConfig,
) -> io::Result<()> {
    let listener = Listeners::bind(&channel_name, "config_out", false)?;
    run_config(listener, config_bytes(config, false)?).await
}

fn config_bytes(config: CanServerConfig, admission: bool) -> io::Result<Vec<u8>> {
    let mut value = serde_json::to_value(config)?;
    if admission {
        value["admission"] = true.into();
    }
    let data = serde_json::to_vec(&value)?;
    if data.len() > u8::MAX as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Serialized config exceeds 255 bytes",
        ));
    }
    Ok(data)
}

async fn run_config(listener: Listeners, data: Vec<u8>) -> io::Result<()> {
    let data = Arc::new(data);
    serve_clients(listener, move |mut client| {
        let data = data.clone();
        async move {
            client.write_all(&data).await?;
            client.shutdown().await
        }
    })
    .await
}

/// Bind every endpoint before publishing readiness or starting any task.
/// A partial failure drops all listeners while the caller still owns the lock.
pub fn start_server(
    name: &str,
    config: CanServerConfig,
    tx: Sender<PendingTx>,
    rx: Receiver<Vec<u8>>,
) -> io::Result<JoinSet<io::Result<()>>> {
    let data = config_bytes(config, true)?;
    let input = Listeners::bind(name, "in", true)?;
    let output = Listeners::bind(name, "out", true)?;
    let config = Listeners::bind(name, "config_out", false)?;
    let mut tasks = JoinSet::new();
    tasks.spawn(run_reader(input, tx, std::convert::identity));
    tasks.spawn(run_writer(output, rx));
    tasks.spawn(run_config(config, data));
    Ok(tasks)
}
