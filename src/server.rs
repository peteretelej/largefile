use std::{sync::Arc, time::Instant};

use rmcp::{
    RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, ErrorCode, ErrorData, Implementation,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations, object,
    },
    service::RequestContext,
};
use tokio::sync::Semaphore;

use crate::{config::Config, read, reply::Budget};

pub struct Server {
    config: Config,
    workers: Arc<Semaphore>,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            workers: Arc::new(Semaphore::new(4)),
        }
    }
}

pub struct Work<'a> {
    cancelled: &'a dyn Fn() -> bool,
    pub deadline: Instant,
}

impl<'a> Work<'a> {
    #[cfg(test)]
    pub fn for_test(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            deadline: Instant::now() + std::time::Duration::from_secs(10),
        }
    }

    pub fn check(&self) -> Result<(), &'static str> {
        if (self.cancelled)() {
            Err("Request cancelled")
        } else if Instant::now() >= self.deadline {
            Err("Deadline reached. Narrow the request")
        } else {
            Ok(())
        }
    }
}

fn dispatch(
    request: CallToolRequestParams,
    work: &Work<'_>,
    budget: &Budget,
) -> Result<CallToolResponse, ErrorData> {
    if let Err(reason) = work.check() {
        return budget.text(true, "", |_| reason.into());
    }
    match request.name.as_ref() {
        "read_content" => {
            let args = request.arguments.unwrap_or_default();
            if args.values().any(serde_json::Value::is_null) {
                return Err(ErrorData::invalid_params("Omit unused arguments instead of null", None));
            }
            let query = serde_json::from_value(serde_json::Value::Object(args))
                .map_err(|e| ErrorData::invalid_params(format!("Check read_content arguments. {e}"), None))?;
            match read::run(query, work, budget.bytes) {
                Ok(page) => budget.text(false, &page.text, |n| page.header(n)),
                Err(reason) => {
                    let scope = if reason == read::NO_MATCH { "complete" } else { "incomplete" };
                    budget.text(true, "", |_| format!("scope={scope} slice=incomplete {reason}"))
                }
            }
        }
        "search_content" | "search_directory" => budget.text(
            true,
            "Use search with absolute paths, pattern and mode (literal or regex) on servers that list it.",
            |_| "Retired search tool. Check tools/list.".into(),
        ),
        _ => Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            "Unknown tool. Check tools/list for available names.",
            None,
        )),
    }
}

impl ServerHandler for Server {
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = object(serde_json::json!({
            "type": "object", "required": ["absolute_file_path"], "additionalProperties": false,
            "properties": {
                "absolute_file_path": {"type": "string"},
                "offset": {"type": "integer", "minimum": 1, "default": 1},
                "limit": {"type": "integer", "minimum": 1, "default": 100},
                "mode": {"type": "string", "enum": ["lines", "head", "tail"], "default": "lines"},
                "pattern": {"type": "string", "minLength": 1, "description": "Case-sensitive literal in lines mode. Overrides offset and includes up to five preceding lines."},
                "fast": {"type": "boolean", "default": false, "description": "Head or tail only. Skip full hash and line totals. Distant changes may go undetected."},
                "continuation": {"type": "string", "description": "Repeat the same arguments with the returned continuation to resume clipped text."}
            }
        }));
        let tool = Tool::new("read_content",
            "Read text directly by one-based line range, head or tail. Verified by default with raw SHA-256. Returned text uses LF endings.",
            schema).with_annotations(ToolAnnotations::new().read_only(true).destructive(false).open_world(false));
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions("Call tools/list for available operations and their arguments.")
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let deadline = self.config.deadline();
        let budget = Budget {
            bytes: self.config.output_bytes,
            legacy: context
                .protocol_version()
                .is_none_or(|v| v.as_str() < ProtocolVersion::V_2026_07_28.as_str()),
            id: context.id,
        };
        let Ok(slot) = self.workers.clone().try_acquire_owned() else {
            return budget.text(true, "", |_| "Server busy. No work started.".into());
        };
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let work = Work {
                cancelled: &|| context.ct.is_cancelled(),
                deadline,
            };
            dispatch(request, &work, &budget)
        })
        .await
        .map_err(|_| {
            ErrorData::internal_error("Worker stopped. Verify state before retrying.", None)
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_and_expiry_are_distinct() {
        let mut work = Work::for_test(&|| false);
        assert_eq!(work.check(), Ok(()));
        work.deadline = Instant::now();
        assert_eq!(work.check(), Err("Deadline reached. Narrow the request"));
        work.cancelled = &|| true;
        assert_eq!(work.check(), Err("Request cancelled"));
    }
}
