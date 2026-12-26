//! Each Windows pipe instance accepts exactly one client. Keep several ready
//! so clients opening together do not all race for a single instance.
use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use std::io;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

pub(super) type Connection = NamedPipeServer;
pub(super) struct Listener {
    name: String,
    pending: FuturesUnordered<BoxFuture<'static, io::Result<Connection>>>,
}

impl Listener {
    pub(super) fn bind(channel: &str, direction: &str) -> io::Result<Self> {
        let listener = Self {
            name: format!(
                r"\\.\pipe\{}",
                crosscan::local::endpoint(channel, direction)?
            ),
            pending: FuturesUnordered::new(),
        };
        for i in 0..8 {
            listener.add_instance(i == 0)?;
        }
        Ok(listener)
    }

    fn add_instance(&self, first: bool) -> io::Result<()> {
        let pipe = ServerOptions::new()
            .first_pipe_instance(first)
            .create(&self.name)?;
        self.pending.push(Box::pin(async move {
            pipe.connect().await?;
            Ok(pipe)
        }));
        Ok(())
    }

    pub(super) async fn accept(&mut self) -> io::Result<Connection> {
        loop {
            let result = self.pending.next().await.expect("pipe pool is never empty");
            self.add_instance(false)?;
            match result {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::NotConnected
                            | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    continue;
                }
                other => return other,
            }
        }
    }
}
