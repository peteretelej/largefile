mod config;
mod edit;
mod file;
mod navigation;
mod read;
mod reply;
mod search;
mod server;
mod walk;

use std::{collections::HashMap, io, sync::Arc};

use rmcp::{
    RoleServer, ServiceExt,
    model::{ClientJsonRpcMessage, ClientNotification, RequestId, ServerJsonRpcMessage},
    service::QuitReason,
    transport::{StdioReader, StdioWriter, Transport, async_rw::AsyncRwTransport, stdio_pipes},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

struct BoundedStdio {
    inner: AsyncRwTransport<RoleServer, StdioReader, StdioWriter>,
    capacity: Arc<Semaphore>,
    pending: HashMap<RequestId, Arc<OwnedSemaphorePermit>>,
    output_bytes: usize,
}

impl Transport<RoleServer> for BoundedStdio {
    type Error = io::Error;

    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        let slot = Arc::new(self.capacity.clone().acquire_owned().await.ok()?);
        let mut message = self.inner.receive().await?;
        match &message {
            ClientJsonRpcMessage::Request(request) => {
                self.pending.insert(request.id.clone(), slot.clone());
            }
            ClientJsonRpcMessage::Notification(note) => {
                // rmcp drops a cancelled request's response without calling send.
                if let ClientNotification::CancelledNotification(cancel) = &note.notification
                    && let Some(id) = &cancel.params.request_id
                {
                    self.pending.remove(id);
                }
            }
            _ => {}
        }
        // Keep cancelled handlers and notification tasks charged until they finish.
        message.insert_extension(slot);
        Some(message)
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = config::Config::from_env();
        let (reader, writer) = stdio_pipes();
        let transport = BoundedStdio {
            inner: AsyncRwTransport::new_server(reader, writer),
            capacity: Arc::new(Semaphore::new(16)),
            pending: HashMap::new(),
            output_bytes: config.output_bytes,
        };
        let running = server::Server::new(config).serve(transport).await?;
        if let QuitReason::JoinError(error) = running.waiting().await? {
            return Err(error.into());
        }
        Ok(())
    })
}
