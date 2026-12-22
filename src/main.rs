mod cli;
mod config;
mod edit;
mod file;
mod navigation;
mod outline;
mod read;
mod reply;
mod search;
mod server;
mod walk;

use std::{collections::HashMap, future::Future, io, pin::Pin, sync::Arc};

use rmcp::{
    RoleServer, ServiceExt,
    model::{
        ClientJsonRpcMessage, ClientNotification, ErrorCode, ErrorData, JsonRpcError,
        JsonRpcVersion2_0, RequestId, ServerJsonRpcMessage,
    },
    service::QuitReason,
    transport::{Transport, async_rw::AsyncRwTransport, stdio_pipes},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{OwnedSemaphorePermit, Semaphore},
};

type BusySend = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

struct BoundedStdio<R: AsyncRead, W: AsyncWrite> {
    inner: AsyncRwTransport<RoleServer, R, W>,
    capacity: Arc<Semaphore>,
    notifications: Arc<Semaphore>,
    pending: HashMap<RequestId, Arc<OwnedSemaphorePermit>>,
    pending_busy: Option<BusySend>,
    output_bytes: usize,
}

impl<R, W> Transport<RoleServer> for BoundedStdio<R, W>
where
    R: AsyncRead + Send + Unpin,
    W: AsyncWrite + Send + Unpin + 'static,
{
    type Error = io::Error;

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            if let Some(send) = self.pending_busy.as_mut() {
                if send.as_mut().await.is_err() {
                    self.pending_busy = None;
                    return None;
                }
                self.pending_busy = None;
            }
            let mut message = self.inner.receive().await?;
            match &message {
                ClientJsonRpcMessage::Notification(note) => {
                    if let ClientNotification::CancelledNotification(cancel) = &note.notification {
                        // rmcp drops a cancelled request's response without calling send.
                        if let Some(id) = &cancel.params.request_id {
                            self.pending.remove(id);
                        }
                        return Some(message);
                    }
                    let Ok(slot) = self.notifications.clone().try_acquire_owned() else {
                        continue;
                    };
                    // Keep notification tasks charged until they finish.
                    message.insert_extension(Arc::new(slot));
                    return Some(message);
                }
                ClientJsonRpcMessage::Request(request) => {
                    if let Ok(slot) = self.capacity.clone().try_acquire_owned() {
                        let slot = Arc::new(slot);
                        self.pending.insert(request.id.clone(), slot.clone());
                        // Keep cancelled handlers charged until they finish.
                        message.insert_extension(slot);
                        return Some(message);
                    }
                    let mut frame = JsonRpcError {
                        jsonrpc: JsonRpcVersion2_0,
                        id: Some(request.id.clone()),
                        error: ErrorData::new(
                            ErrorCode(-32000),
                            "Server busy. No work started.",
                            None,
                        ),
                    };
                    reply::fit_error(&mut frame, self.output_bytes);
                    // Persist the send future on self so select! cancellation never drops the reply.
                    self.pending_busy = Some(Box::pin(
                        self.inner.send(ServerJsonRpcMessage::Error(frame)),
                    ));
                }
                _ => return Some(message),
            }
        }
    }

    fn send(
        &mut self,
        mut message: ServerJsonRpcMessage,
    ) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let id = match &mut message {
            ServerJsonRpcMessage::Response(response) => Some(&response.id),
            ServerJsonRpcMessage::Error(frame) => {
                reply::fit_error(frame, self.output_bytes);
                frame.id.as_ref()
            }
            _ => None,
        };
        let slot = id.and_then(|id| self.pending.remove(id));
        let send = self.inner.send(message);
        async move {
            let _slot = slot;
            send.await
        }
    }

    async fn close(&mut self) -> io::Result<()> {
        self.inner.close().await
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !args.is_empty() {
        std::process::exit(cli::run(args));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = config::Config::from_env();
        let (reader, writer) = stdio_pipes();
        let transport = BoundedStdio {
            inner: AsyncRwTransport::new_server(reader, writer),
            capacity: Arc::new(Semaphore::new(16)),
            notifications: Arc::new(Semaphore::new(16)),
            pending: HashMap::new(),
            pending_busy: None,
            output_bytes: config.output_bytes,
        };
        let running = server::Server::new(config).serve(transport).await?;
        if let QuitReason::JoinError(error) = running.waiting().await? {
            return Err(error.into());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn cancellation_passes_and_excess_request_returns_busy_at_capacity() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
            let (server_write, client_read) = tokio::io::duplex(64 * 1024);
            let mut transport = BoundedStdio {
                inner: AsyncRwTransport::new(server_read, server_write),
                capacity: Arc::new(Semaphore::new(16)),
                notifications: Arc::new(Semaphore::new(16)),
                pending: HashMap::new(),
                pending_busy: None,
                output_bytes: 8000,
            };

            let mut held = Vec::new();
            for id in 1..=16 {
                let line = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{}}}}"#);
                client_write.write_all(line.as_bytes()).await.unwrap();
                client_write.write_all(b"\n").await.unwrap();
                let msg = transport.receive().await.unwrap();
                assert!(matches!(msg, ClientJsonRpcMessage::Request(_)));
                held.push(msg);
            }
            assert_eq!(transport.capacity.available_permits(), 0);

            // Send an excess request (#17) followed by a cancellation for #1.
            client_write
                .write_all(
                    concat!(
                        r#"{"jsonrpc":"2.0","id":17,"method":"ping","params":{}}"#,
                        "\n",
                        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
                        "\n",
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();

            // Cancellation must arrive immediately while all 16 slots remain occupied.
            let cancelled = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                transport.receive(),
            )
            .await
            .expect("cancellation blocked at capacity")
            .unwrap();
            assert!(matches!(
                cancelled,
                ClientJsonRpcMessage::Notification(ref n)
                    if matches!(n.notification, ClientNotification::CancelledNotification(_))
            ));
            assert!(!transport.pending.contains_key(&RequestId::Number(1)));

            // Excess request #17 received an immediate busy error.
            let mut reader = BufReader::new(client_read);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(reply["id"], 17);
            assert_eq!(reply["error"]["code"], -32000);
            assert_eq!(reply["error"]["message"], "Server busy. No work started.");

            // Dropping cancelled request #1 releases its permit for request #18.
            held.remove(0);
            assert_eq!(transport.capacity.available_permits(), 1);
            client_write
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":18,\"method\":\"ping\",\"params\":{}}\n")
                .await
                .unwrap();
            let next = transport.receive().await.unwrap();
            assert!(matches!(next, ClientJsonRpcMessage::Request(ref r) if r.id == RequestId::Number(18)));
        });
    }
}
