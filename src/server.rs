use std::{future::Future, pin::pin, sync::Arc, task::Poll, time::Instant};

use rmcp::{
    RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, ErrorCode, ErrorData, Implementation,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations, object,
    },
    service::RequestContext,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{config::Config, edit, navigation, read, reply::Budget, search, walk};

pub struct Server {
    config: Arc<Config>,
    workers: Arc<Semaphore>,
    mutation: Arc<Semaphore>,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Self {
            config: Arc::new(config),
            workers: Arc::new(Semaphore::new(4)),
            mutation: Arc::new(Semaphore::new(1)),
        }
    }
}

pub struct Work<'a> {
    cancelled: &'a dyn Fn() -> bool,
    pub deadline: Instant,
    timed: bool,
    pub cursor_domain: &'a [u8],
}

impl<'a> Work<'a> {
    pub fn cli(config: &Config, cursor_domain: &'a [u8]) -> Self {
        Self {
            cancelled: &|| false,
            timed: true,
            deadline: config.deadline(),
            cursor_domain,
        }
    }

    #[cfg(test)]
    pub fn for_test(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            timed: true,
            deadline: Instant::now() + std::time::Duration::from_secs(10),
            cursor_domain: b"",
        }
    }

    pub fn with_timing(&self, timed: bool) -> Self {
        Self { timed, ..*self }
    }

    pub fn check(&self) -> Result<(), &'static str> {
        if (self.cancelled)() {
            Err("Request cancelled")
        } else if self.timed && Instant::now() >= self.deadline {
            Err("Deadline reached. Narrow the request")
        } else {
            Ok(())
        }
    }
}

fn arguments<T: serde::de::DeserializeOwned>(
    request: CallToolRequestParams,
) -> Result<T, ErrorData> {
    let args = request.arguments.unwrap_or_default();
    if args.values().any(serde_json::Value::is_null) {
        return Err(ErrorData::invalid_params(
            "Omit unused arguments instead of null",
            None,
        ));
    }
    serde_json::from_value(serde_json::Value::Object(args)).map_err(|e| {
        ErrorData::invalid_params(format!("Check {} arguments. {e}", request.name), None)
    })
}

fn parse_mutation(
    request: CallToolRequestParams,
    config: &Config,
) -> Result<edit::Query, ErrorData> {
    if request.name == "edit_content" {
        if let Some(serde_json::Value::Array(changes)) =
            request.arguments.as_ref().and_then(|a| a.get("changes"))
            && (changes.is_empty()
                || changes.len() > config.max_batch_changes
                || changes.iter().any(|c| !c.is_object()))
        {
            return Err(ErrorData::invalid_params(
                format!(
                    "Provide 1 to {} search and replace objects",
                    config.max_batch_changes
                ),
                None,
            ));
        }
        Ok(edit::Query::Edit(arguments(request)?))
    } else {
        Ok(edit::Query::Revert(arguments(request)?))
    }
}

async fn wait_for_mutation(
    mutation: Arc<Semaphore>,
    cancelled: impl Future<Output = ()>,
    deadline: Instant,
) -> Result<Result<OwnedSemaphorePermit, &'static str>, ErrorData> {
    let mut cancelled = pin!(cancelled);
    let mut sleep = pin!(tokio::time::sleep_until(tokio::time::Instant::from_std(
        deadline
    )));
    let mut acquire = pin!(mutation.acquire_owned());
    std::future::poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Err("Request cancelled")));
        }
        if sleep.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(Err("Deadline reached. Narrow the request")));
        }
        match acquire.as_mut().poll(cx) {
            Poll::Ready(Ok(permit)) => Poll::Ready(Ok(Ok(permit))),
            Poll::Ready(Err(_)) => Poll::Ready(Err(ErrorData::internal_error(
                "Mutation worker stopped. Verify state before retrying.",
                None,
            ))),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

fn mutate(
    query: edit::Query,
    work: &Work<'_>,
    budget: &Budget,
    config: &Config,
) -> Result<CallToolResponse, ErrorData> {
    let plan = match edit::prepare(query, config, work) {
        Ok(plan) => plan,
        Err(reason) => return budget.text(true, &reason, |_| "committed=false".into()),
    };
    if plan.preview {
        return budget.text(false, &plan.diff, |_| {
            format!(
                "committed=false preview=true content_hash={} proposed_hash={}",
                plan.before, plan.after
            )
        });
    }
    let status = format!(
        "committed=true backup_id={} content_hash={}",
        plan.id, plan.after
    );
    let success = budget.text(false, &plan.diff, |_| status.clone())?;
    let sync = budget.text(true, "", |_| {
        format!("{status} sync=failed retention=skipped")
    })?;
    let cleanup = budget.text(true, "", |_| format!("{status} retention=incomplete"))?;
    match plan.commit(config, work) {
        Ok(edit::Committed::Complete) => Ok(success),
        Ok(edit::Committed::RetentionIncomplete) => Ok(cleanup),
        Ok(edit::Committed::SyncFailed) => Ok(sync),
        Err(reason) => budget.text(true, &reason, |_| "committed=false".into()),
    }
}

fn dispatch(
    request: CallToolRequestParams,
    work: &Work<'_>,
    budget: &Budget,
    config: &Config,
) -> Result<CallToolResponse, ErrorData> {
    match request.name.as_ref() {
        "read_content" | "get_overview" | "read_enclosing" => {
            if let Err(reason) = work.check() {
                return budget.text(true, "", |_| reason.into());
            }
            let render = |result: Result<read::Page, String>| match result {
                Ok(page) => budget.text(false, &page.text, |n| page.header(n)),
                Err(reason) => {
                    let scope = if reason == read::NO_MATCH { "complete" } else { "incomplete" };
                    budget.text(true, "", |_| format!("scope={scope} slice=incomplete {reason}"))
                }
            };
            let query = match request.name.as_ref() {
                "get_overview" => navigation::Query::Overview(arguments(request)?),
                "read_enclosing" => navigation::Query::Enclosing(arguments(request)?),
                _ => {
                    let query: read::Query = arguments(request)?;
                    if !query.semantic() {
                        return render(read::run(query, work, budget.bytes));
                    }
                    navigation::Query::Semantic(query)
                }
            };
            match navigation::run(&query, work, config) {
                Ok(navigation::Output::Binary(status)) => budget.text(false, "", |_| status.clone()),
                Ok(navigation::Output::Text(page)) => render(Ok(*page)),
                Ok(navigation::Output::Overview(_)) => render(Err("Unexpected structured overview".into())),
                Err(reason) if matches!(query, navigation::Query::Overview(_)) => {
                    Err(ErrorData::invalid_params(reason, None))
                }
                Err(reason) => render(Err(reason)),
            }
        }
        "search" | "search_content" => {
            let query = if request.name == "search_content" {
                let legacy: search::LegacyQuery = arguments(request)?;
                search::Query::try_from(legacy)
                    .map_err(|e| ErrorData::invalid_params(e, None))?
            } else {
                arguments(request)?
            };
            let page = search::run(query, work, config)
                .map_err(|e| ErrorData::invalid_params(e, None))?;
            budget.rows(page.len(), page.first_provisional(), |n| page.render(n, false))
                .or_else(|e| {
                    if page.len() > 0 {
                        budget.rows(1, None, |n| page.render(n, true))
                    } else {
                        Err(e)
                    }
                })
        }
        "list_directory" | "find_files" => {
            let query = if request.name == "list_directory" {
                walk::Query::List(arguments(request)?)
            } else {
                walk::Query::Find(arguments(request)?)
            };
            let page = walk::discover(query, work, config)
                .map_err(|e| ErrorData::invalid_params(e, None))?;
            budget.rows(page.rows.len(), None, |n| page.render(n))
        }
        "search_directory" => budget.text(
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
        let encoding = serde_json::json!({
            "type":"string", "minLength":1,
            "description":"Strict source encoding for one file. Omit to detect. Legacy mappings use encoding_rs and can differ from other decoders."
        });
        let schema = object(serde_json::json!({
            "type": "object", "required": ["absolute_file_path"], "additionalProperties": false,
            "properties": {
                "absolute_file_path": {"type": "string"},
                "encoding": encoding,
                "offset": {"type": "integer", "minimum": 1, "default": 1},
                "limit": {"type": "integer", "minimum": 1, "default": 100},
                "mode": {"type": "string", "enum": ["lines", "head", "tail", "semantic"], "default": "lines"},
                "pattern": {"type": "string", "minLength": 1, "description": "Case-sensitive literal. Overrides offset. Lines mode includes up to five preceding lines. Semantic mode targets the matching line."},
                "fast": {"type": "boolean", "default": false, "description": "Head or tail only. Skip full hash and line totals. Distant changes may go undetected."},
                "continuation": {"type": "string", "description": "Repeat the same arguments with the returned continuation to resume clipped text."}
            }
        }));
        let tool = Tool::new("read_content",
            "Read one-based lines, head or tail. LF ends a line. CRLF returns LF and lone CR is data. Semantic mode reads a definition or Markdown section at offset with a context fallback, ignoring limit. Verified by default with raw SHA-256.",
            schema).with_annotations(ToolAnnotations::new().read_only(true).destructive(false).open_world(false));
        let mut tools = vec![tool];
        let overview = object(serde_json::json!({
            "type":"object","required":["absolute_file_path"],"additionalProperties":false,
            "properties":{
                "absolute_file_path":{"type":"string"},
                "encoding": encoding,
                "changed_lines":{"type":"array","description":"Inclusive [start,end] or [start,end,type] ranges. Defaults to modified.","items":{
                    "type":"array","minItems":2,"maxItems":3,
                    "prefixItems":[{"type":"integer","minimum":1},{"type":"integer","minimum":1},{"type":"string","enum":["added","modified","removed"]}]
                }},
                "continuation":{"type":"string","description":"Repeat the same arguments to resume a clipped outline."}
            }
        }));
        let enclosing = object(serde_json::json!({
            "type":"object","required":["absolute_file_path","line"],"additionalProperties":false,
            "properties":{
                "absolute_file_path":{"type":"string"},
                "encoding": encoding,
                "line":{"type":"integer","minimum":1},
                "depth":{"type":"integer","minimum":1,"default":1},
                "context_lines":{"type":"integer","minimum":1,"default":40},
                "continuation":{"type":"string","description":"Repeat the same arguments to resume clipped text."}
            }
        }));
        for (name, description, schema) in [
            (
                "get_overview",
                "Inspect size, encoding, raw text hash, long lines and search hints. Outline rows show one-based inclusive range, type, change and name. Syntax work is limited to 2 MiB decoded text and 50,000 symbols.",
                overview,
            ),
            (
                "read_enclosing",
                "Read the innermost code definition or Markdown section at a line. Increase depth to select a parent. Falls back to a centered context window. Span is the full requested range.",
                enclosing,
            ),
        ] {
            tools.push(
                Tool::new(name, description, schema).with_annotations(
                    ToolAnnotations::new()
                        .read_only(true)
                        .destructive(false)
                        .open_world(false),
                ),
            );
        }
        let search = serde_json::json!({
            "encoding": encoding,
            "paths":{"type":"array","minItems":1,"items":{"type":"string","minLength":1}},
            "pattern":{"type":"string","minLength":1,"maxLength":8192},
            "mode":{"type":"string","enum":["literal","regex"]},
            "case_sensitive":{"type":"boolean","default":false},
            "include_pattern":{"type":"string","default":"*","description":"Filename glob"},
            "context_lines":{"type":"integer","minimum":0,"maximum":50,"description":"Lines before and after a hit. Defaults to two for one file and zero for multi-file search."},
            "invert":{"type":"boolean","default":false},
            "count_only":{"type":"boolean","default":false,"description":"Page per-file line counts. Incompatible with locations_only."},
            "locations_only":{"type":"boolean","default":false,"description":"Return one-based line and character column without snippets."},
            "continuation":{"type":"string","description":"Repeat the same arguments to resume at the first undelivered result or unchecked file. Tree changes may affect later pages."}
        });
        let list = serde_json::json!({
            "absolute_dir_path":{"type":"string"},
            "max_depth":{"type":"integer","minimum":1,"default":1},
            "max_entries":{"type":"integer","minimum":1,"maximum":1000}
        });
        let find = serde_json::json!({
            "absolute_dir_path":{"type":"string"},
            "pattern":{"type":"string","minLength":1,"maxLength":8192},
            "fuzzy":{"type":"boolean","default":false},
            "max_depth":{"type":"integer","minimum":1}
        });
        for (name, description, mut props, required) in [
            (
                "search",
                "Search LF-delimited lines in absolute files or directories. Use literal text or Rust regex. For inferred_encoding, retry the file with a known encoding. Follow continuation for clipped evidence.",
                search,
                vec!["paths", "pattern", "mode"],
            ),
            (
                "list_directory",
                "List an absolute directory with child counts and sizes. Directories first, without following links.",
                list,
                vec!["absolute_dir_path"],
            ),
            (
                "find_files",
                "Find files under an absolute directory by filename glob or optional fuzzy name. Complete scans return newest files first.",
                find,
                vec!["absolute_dir_path", "pattern"],
            ),
        ] {
            props["include_hidden"] = serde_json::json!({"type":"boolean","default":false});
            props["respect_gitignore"] = serde_json::json!({"type":"boolean","description":"Honor inherited .gitignore and .ignore rules. Defaults to server setting."});
            if name != "list_directory" {
                props["max_results"] =
                    serde_json::json!({"type":"integer","minimum":1,"maximum":500});
            }
            let schema = object(
                serde_json::json!({"type":"object","required":required,"additionalProperties":false,"properties":props}),
            );
            tools.push(
                Tool::new(name, description, schema).with_annotations(
                    ToolAnnotations::new()
                        .read_only(true)
                        .destructive(false)
                        .open_world(false),
                ),
            );
        }
        let legacy_search = object(serde_json::json!({
            "type": "object",
            "required": ["absolute_file_path", "pattern"],
            "additionalProperties": false,
            "properties": {
                "absolute_file_path": {"type": "string", "minLength": 1},
                "encoding": encoding,
                "pattern": {"type": "string", "minLength": 1, "maxLength": 8192},
                "regex": {"type": "boolean", "default": false},
                "case_sensitive": {"type": "boolean", "default": false},
                "context_lines": {"type": "integer", "minimum": 0, "maximum": 50, "default": 2},
                "invert": {"type": "boolean", "default": false},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 500, "default": 20},
                "count_only": {"type": "boolean", "default": false},
                "locations_only": {"type": "boolean", "default": false},
                "continuation": {"type": "string"}
            }
        }));
        tools.push(
            Tool::new(
                "search_content",
                "Deprecated alias for search on one file. Prefer search with paths and mode (literal or regex).",
                legacy_search,
            )
            .with_annotations(
                ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false)
                    .open_world(false),
            ),
        );
        let edit = object(serde_json::json!({
            "type":"object", "required":["absolute_file_path","changes"], "additionalProperties":false,
            "properties":{
                "absolute_file_path":{"type":"string"},
                "changes":{"type":"array","minItems":1,"maxItems":self.config.max_batch_changes,
                    "items":{"type":"object","additionalProperties":false,"required":["search","replace"],
                        "properties":{"search":{"type":"string","minLength":1},"replace":{"type":"string"}}}},
                "preview":{"type":"boolean","default":false},
                "expected_hash":{"type":"string","pattern":"^[0-9a-f]{64}$","description":"Raw SHA-256 from a verified read or preview."}
            }
        }));
        let revert = object(serde_json::json!({
            "type":"object","required":["absolute_file_path"],"additionalProperties":false,
            "properties":{"absolute_file_path":{"type":"string"},"backup_id":{"type":"string","minLength":1}}
        }));
        for (name, description, schema) in [
            (
                "edit_content",
                "Apply a batch to one file, or preview without writing. Each literal must match exactly once in the original with no overlaps. LF adapts to local endings. Returns a diff and, on commit, an undo ID. After interrupted delivery check the file hash before any further edit.",
                edit,
            ),
            (
                "revert_edit",
                "Restore exact bytes by backup_id or from the latest backup. Saves the current file as a new backup_id for undo. After interrupted delivery verify file state before proceeding.",
                revert,
            ),
        ] {
            tools.push(
                Tool::new(name, description, schema).with_annotations(
                    ToolAnnotations::new()
                        .read_only(false)
                        .destructive(true)
                        .open_world(false),
                ),
            );
        }
        Ok(ListToolsResult::with_all_items(tools))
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
        let config = self.config.clone();
        let budget = Budget {
            bytes: self.config.output_bytes,
            legacy: context
                .protocol_version()
                .is_none_or(|v| v.as_str() < ProtocolVersion::V_2026_07_28.as_str()),
            id: context.id,
        };
        let mutating = matches!(request.name.as_ref(), "edit_content" | "revert_edit");
        let work_item = if mutating {
            let query = parse_mutation(request, &config)?;
            let permit =
                match wait_for_mutation(self.mutation.clone(), context.ct.cancelled(), deadline)
                    .await?
                {
                    Ok(permit) => permit,
                    Err(reason) => return budget.text(true, reason, |_| "committed=false".into()),
                };
            Err((query, permit))
        } else {
            Ok(request)
        };
        let Ok(slot) = self.workers.clone().try_acquire_owned() else {
            return if mutating {
                budget.text(true, "Server busy. No work started.", |_| {
                    "committed=false".into()
                })
            } else {
                budget.text(true, "", |_| "Server busy. No work started.".into())
            };
        };
        let result = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            match work_item {
                Err((query, _permit)) => {
                    let work = Work {
                        cancelled: &|| context.ct.is_cancelled(),
                        deadline,
                        timed: true,
                        cursor_domain: b"largefile-mcp:lf",
                    };
                    mutate(query, &work, &budget, &config)
                }
                Ok(request) => {
                    let work = Work {
                        cancelled: &|| context.ct.is_cancelled(),
                        deadline,
                        timed: !matches!(request.name.as_ref(), "list_directory" | "find_files"),
                        cursor_domain: b"largefile-mcp:lf",
                    };
                    dispatch(request, &work, &budget, &config)
                }
            }
        })
        .await;
        match result {
            Ok(response) => response,
            Err(_) => {
                if mutating {
                    self.mutation.close();
                }
                Err(ErrorData::internal_error(
                    "Worker stopped. Verify state before retrying.",
                    None,
                ))
            }
        }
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

    #[test]
    fn mutation_wait_preserves_worker_slots_and_respects_cancellation_and_deadline() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let server = Server::new(Config::from_env());
            let held = server.mutation.clone().acquire_owned().await.unwrap();
            let cancel = Arc::new(tokio::sync::Notify::new());
            let waiter_cancel = cancel.clone();
            let waiter_mutation = server.mutation.clone();
            let future_deadline = Instant::now() + std::time::Duration::from_secs(10);
            let waiting = tokio::spawn(async move {
                wait_for_mutation(waiter_mutation, waiter_cancel.notified(), future_deadline).await
            });
            tokio::task::yield_now().await;
            assert!(!waiting.is_finished());
            assert_eq!(server.workers.available_permits(), 4);

            cancel.notify_one();
            let cancelled = waiting.await.unwrap().unwrap();
            assert_eq!(cancelled.err(), Some("Request cancelled"));

            let expired = wait_for_mutation(
                server.mutation.clone(),
                std::future::pending(),
                Instant::now() + std::time::Duration::from_millis(10),
            )
            .await
            .unwrap();
            assert_eq!(expired.err(), Some("Deadline reached. Narrow the request"));

            drop(held);
            let acquired = wait_for_mutation(
                server.mutation.clone(),
                std::future::pending(),
                Instant::now() + std::time::Duration::from_secs(10),
            )
            .await
            .unwrap();
            assert!(acquired.is_ok());
            drop(acquired);

            server.mutation.close();
            let closed = wait_for_mutation(
                server.mutation.clone(),
                std::future::pending(),
                Instant::now() + std::time::Duration::from_secs(10),
            )
            .await
            .unwrap_err();
            assert!(closed.message.contains("Mutation worker stopped"));
        });
    }

    #[test]
    fn busy_rejection_includes_committed_false_only_for_mutations() {
        use rmcp::{ServiceExt, transport::async_rw::AsyncRwTransport};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("sample.txt");
            std::fs::write(&path, "before").unwrap();
            let mut config = Config::from_env();
            config.backup_dir = Some(dir.path().join("backups"));

            let server = Server::new(config);
            let held = server.workers.clone().acquire_many_owned(4).await.unwrap();

            let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
            let (server_write, client_read) = tokio::io::duplex(64 * 1024);
            let task = tokio::spawn(async move {
                let running = server
                    .serve(AsyncRwTransport::new(server_read, server_write))
                    .await
                    .unwrap();
                let _ = running.waiting().await;
            });

            let mut reader = BufReader::new(client_read);
            async fn send_and_read<W, R>(
                write: &mut W,
                reader: &mut BufReader<R>,
                payload: &serde_json::Value,
            ) -> serde_json::Value
            where
                W: tokio::io::AsyncWrite + Unpin,
                R: tokio::io::AsyncRead + Unpin,
            {
                write
                    .write_all(serde_json::to_string(payload).unwrap().as_bytes())
                    .await
                    .unwrap();
                write.write_all(b"\n").await.unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                serde_json::from_str(&line).unwrap()
            }

            let init = send_and_read(
                &mut client_write,
                &mut reader,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 0,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": {"name": "test", "version": "1"}
                    }
                }),
            )
            .await;
            assert_eq!(init["id"], 0);
            client_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n",
                )
                .await
                .unwrap();

            let edit_reply = send_and_read(
                &mut client_write,
                &mut reader,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "edit_content",
                        "arguments": {
                            "absolute_file_path": path.to_string_lossy(),
                            "changes": [{"search": "before", "replace": "after"}]
                        }
                    }
                }),
            )
            .await;
            assert_eq!(edit_reply["result"]["isError"], true);
            let edit_text = edit_reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(edit_text.starts_with("committed=false\n"), "{edit_text}");
            assert!(
                edit_text.contains("Server busy. No work started."),
                "{edit_text}"
            );

            let read_reply = send_and_read(
                &mut client_write,
                &mut reader,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "read_content",
                        "arguments": {
                            "absolute_file_path": path.to_string_lossy()
                        }
                    }
                }),
            )
            .await;
            assert_eq!(read_reply["result"]["isError"], true);
            let read_text = read_reply["result"]["content"][0]["text"].as_str().unwrap();
            assert_eq!(read_text, "Server busy. No work started.");

            drop(held);
            drop(client_write);
            task.await.unwrap();
        });
    }
}
