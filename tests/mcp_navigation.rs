mod common;

use std::{fmt::Write as _, fs, path::Path};

use common::{DEFAULT_WIRE_LIMIT, McpSession, TestWorkspace, ToolReply, sha256_file, sha256_hex};
use serde_json::{Value, json};

fn lines(text: &str, first: usize, last: usize) -> String {
    text.split_inclusive('\n')
        .skip(first - 1)
        .take(last - first + 1)
        .collect()
}

fn delivered(page: &ToolReply) -> &str {
    if page.has("continuation") {
        assert_eq!(page.field("slice"), "incomplete");
        let part = page.body.strip_prefix("delivery=clipped\n").unwrap();
        assert!(!part.is_empty());
        part
    } else {
        assert_eq!(page.field("slice"), "complete");
        assert_eq!(page.field("delivery"), "complete");
        &page.body
    }
}

fn collect_pages(
    session: &mut McpSession,
    tool: &str,
    request: &mut Value,
    limit: usize,
) -> (ToolReply, String) {
    let first = session.call_tool_with_limit(tool, request.clone(), limit);
    let mut next = None;
    let mut text = String::new();
    let mut pages = 1;
    loop {
        let page = next.as_ref().unwrap_or(&first);
        assert_eq!(page.field("content_hash"), first.field("content_hash"));
        assert_eq!(page.get("enclosing_symbol"), first.get("enclosing_symbol"));
        text.push_str(delivered(page));
        let Some(cursor) = page.get("continuation") else {
            return (first, text);
        };
        assert_eq!(page.usize_field("next_byte"), text.len());
        assert!(pages < 50, "{tool} did not finish in 50 pages");
        request["continuation"] = json!(cursor);
        next = Some(session.call_tool_with_limit(tool, request.clone(), limit));
        pages += 1;
    }
}

fn assert_window(page: &ToolReply, first: usize) {
    let count = delivered(page).split_inclusive('\n').count();
    assert_eq!(page.usize_field("start_line"), first);
    assert_eq!(page.usize_field("lines_returned"), count);
    assert_eq!(page.usize_field("end_line"), first + count - 1);
}

fn check_definition(session: &mut McpSession, path: &Path, label: &str, first: usize, last: usize) {
    let raw = fs::read_to_string(path).unwrap();
    let hash = sha256_hex(raw.as_bytes());
    let source = raw.replace("\r\n", "\n");
    let expected = lines(&source, first, last);
    let pattern = expected.lines().next().unwrap().trim();
    let span = format!("{first}-{last}");
    let target = usize::midpoint(first, last);
    let mut args = json!({"absolute_file_path": path});
    let (overview, rows) = collect_pages(session, "get_overview", &mut args, DEFAULT_WIRE_LIMIT);
    assert_eq!(overview.field("outline_status"), "ok", "{path:?}");
    assert_eq!(overview.field("content_hash"), hash);
    assert_eq!(overview.usize_field("line_count"), source.lines().count());
    let prefix = format!("{span} ");
    let suffix = format!(" - {label}");
    assert!(
        rows.lines()
            .any(|row| row.starts_with(&prefix) && row.ends_with(&suffix)),
        "{path:?} missing {span} {label} in {rows}"
    );

    for (tool, mut args, mode) in [
        ("read_enclosing", json!({"line": target}), "enclosing"),
        (
            "read_content",
            json!({"mode": "semantic", "offset": target}),
            "semantic",
        ),
        (
            "read_content",
            json!({"mode": "semantic", "pattern": pattern}),
            "semantic",
        ),
    ] {
        args["absolute_file_path"] = json!(path);
        let by_pattern = args.get("pattern").is_some();
        let reply = session.call_tool(tool, args);
        if by_pattern {
            assert_eq!(reply.usize_field("match_line"), first, "{path:?}");
        }
        assert_eq!(reply.field("mode"), mode, "{path:?}");
        assert_eq!(reply.field("enclosing_symbol"), label, "{path:?}");
        assert_eq!(reply.field("content_hash"), hash);
        assert_eq!(reply.field("span"), span);
        assert_eq!(reply.body, expected, "{path:?}");
        assert_window(&reply, first);
    }
}

const HEADER: &str = "typedef int Count;\nconst char *title(void);\nvoid (*callback)(void);\nstruct Foo *f(void) {\n    return 0;\n}\n";
const SCRIPT: &str = "interface Shape {\n val width: Int\n fun area(): Int {\n val local = 0\n return local\n }\n}\n";

#[test]
fn git_lines_select_the_changed_definition_and_statement() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for (source, line, last) in [
        ("def bare():\r    x = 1\n    return 2\n", 2, 2),
        ("def bare():\r\n    x = 1\r\n    return 2\r\n", 3, 3),
        ("\u{feff}def bare():\r    x = 1\n    return 2", 2, 2),
    ] {
        let path = ws.write_text("sample.py", source);
        let expected = source.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let search = session.call_tool(
            "search",
            json!({"paths":[path], "mode":"literal","pattern":"return 2","locations_only":true}),
        );
        assert!(search.body.ends_with(&format!("{line}:5")));
        let (status, selected) = session.read_content(&path, json!({"offset":line,"limit":1}));
        assert_eq!(selected, lines(&expected, line, line));
        assert_eq!(selected.trim(), "return 2");
        assert_eq!(status["content_hash"], sha256_hex(source.as_bytes()));
        let overview = session.call_tool(
            "get_overview",
            json!({"absolute_file_path":path, "changed_lines":[[line,line]]}),
        );
        assert_eq!(
            overview.body,
            format!("1-{last} function modified def bare()\n")
        );
        let enclosed = session.call_tool(
            "read_enclosing",
            json!({"absolute_file_path":path,"line":line}),
        );
        assert_eq!(enclosed.field("enclosing_symbol"), "def bare()");
        assert_eq!(enclosed.body, expected);
    }
    let path = ws.write_text(
        "two.py",
        "def first():\r    x = 1\n    return 2\n\ndef second():\r    x = 1\n    return 2\n",
    );
    let overview = session.call_tool(
        "get_overview",
        json!({"absolute_file_path":path, "changed_lines":[[5,5,"added"]]}),
    );
    assert_eq!(
        overview.body,
        "1-2 function - def first()\n4-5 function modified def second()\n"
    );
    let (status, body) = session.read_content(&path, json!({"mode":"semantic","offset":5}));
    assert_eq!(status["enclosing_symbol"], "def second()");
    assert_eq!(body, "def second():\r    x = 1\n    return 2\n");
    session.close_and_wait();
}

#[test]
fn semantic_literal_distinguishes_headings_on_one_source_line() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let text = "# One\r# Two\nbody\n";
    let path = ws.write_text("sections.md", text);
    let (status, body) = session.read_content(&path, json!({"mode":"semantic","pattern":"# Two"}));
    assert_eq!(status["match_line"], "1");
    assert_eq!(status["enclosing_symbol"], "# Two");
    assert_eq!(status["span"], "1-2");
    assert_eq!(body, text);
    let (status, body) = session.read_content(&path, json!({"mode":"semantic","offset":1}));
    assert_eq!(status["enclosing_symbol"], "# One");
    assert_eq!(body, "# One\r# Two\n");
    session.close_and_wait();
}

#[test]
fn test_navigation_grammars_all_languages() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for (file, label, first, last) in [
        ("python/nested_class.py", "def process()", 12, 17),
        ("javascript/nested_arrow.js", "def on()", 10, 15),
        ("typescript/vscode-extension.ts", "function wrap()", 45, 56),
        ("rust/serde-derive.rs", "fn precondition()", 71, 74),
        ("go/docker-daemon.go", "ID()", 158, 160),
        ("go/docker-daemon.go", "struct Daemon", 99, 155),
        (
            "java/spring-application.java",
            "getApplicationName()",
            72,
            72,
        ),
        (
            "java/spring-application.java",
            "interface ApplicationContext",
            59,
            116,
        ),
        ("csharp/inventory-service.cs", "Value()", 33, 36),
        (
            "powershell/deploy-pipeline.ps1",
            "function Resolve-Target",
            5,
            8,
        ),
        ("bash/backup-runner.sh", "rotate_backups()", 10, 13),
        ("c/geometry.c", "distance_squared()", 15, 19),
        ("cpp/greeter.cpp", "greet()", 10, 12),
        ("ruby/task-runner.rb", "def self.merge", 15, 20),
        ("php/order-repository.php", "add()", 24, 27),
        ("kotlin/shape-utils.kt", "fun describe()", 17, 19),
    ] {
        check_definition(
            &mut session,
            &common::test_data_path(file),
            label,
            first,
            last,
        );
    }
    for (file, param) in [("render.JSX", "n"), ("render.TSX", "n: number")] {
        let source =
            format!("// 文\r\nfunction Render({param}) {{\r  return <div>{{n}}</div>;\n}}");
        check_definition(
            &mut session,
            &ws.write_text(file, &source),
            "function Render()",
            2,
            3,
        );
    }
    check_definition(&mut session, &ws.write_text("api.H", HEADER), "f()", 4, 6);
    check_definition(
        &mut session,
        &ws.write_text("member.kts", SCRIPT),
        "fun area()",
        3,
        6,
    );
    let annotation = ws.write_text(
        "Marker.java",
        "public @interface Marker {\n    String value();\n}\n",
    );
    check_definition(&mut session, &annotation, "@interface Marker", 1, 3);
    session.close_and_wait();
}

#[test]
fn test_navigation_markdown_sections_and_changed_lines() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_ENABLE_TREE_SITTER", "false")]);
    let source = concat!(
        "intro\n# C#\n##\n",
        "````\n# hidden\n```\n# hidden\n````\n\n",
        "## B ##\n~~~\n# hidden\n~~~~\n\n# C\n"
    );
    let mixed = format!("{}\n", source.trim_end().replace('\n', "\r\n"));
    let utf16 = common::encode_utf16le(&mixed, true);
    for (path, encoding) in [
        (ws.write_text("guide.md", source), "UTF-8"),
        (ws.write_bytes("文.MARKDOWN", &utf16), "UTF-16LE"),
    ] {
        let hash = sha256_file(&path);
        let overview = session.call_tool(
            "get_overview",
            json!({
                "absolute_file_path": path,
                "changed_lines": [
                    [5, 8, "added"], [3, 4, "added"], [8, 9, "added"],
                    [11, 11, "removed"], [15, 15]
                ]
            }),
        );
        assert_eq!(overview.field("outline_status"), "ok");
        assert_eq!(overview.field("encoding"), encoding);
        assert_eq!(overview.field("content_hash"), hash);
        assert_eq!(overview.usize_field("changed_symbols"), 4);
        assert_eq!(
            overview.body,
            concat!(
                "2-14 h1 modified C#\n3-9 h2 added h2\n",
                "10-14 h2 removed B\n15-15 h1 modified C\n"
            )
        );
        for (depth, first, last, label) in
            [(1, 3, 9, "##"), (2, 2, 14, "# C#"), (30, 2, 14, "# C#")]
        {
            let section = session.call_tool(
                "read_enclosing",
                json!({
                    "absolute_file_path": path, "line": 5, "depth": depth
                }),
            );
            assert_eq!(section.field("mode"), "enclosing");
            assert_eq!(section.field("span"), format!("{first}-{last}"));
            assert_eq!(section.field("enclosing_symbol"), label);
            assert_eq!(section.field("content_hash"), hash);
            assert_eq!(section.body, lines(source, first, last));
        }
        let intro = session.call_tool(
            "read_enclosing",
            json!({
                "absolute_file_path": path, "line": 1, "context_lines": 2
            }),
        );
        assert_eq!(intro.field("mode"), "context_window");
        assert_eq!(intro.field("fallback"), "preamble");
        assert!(!intro.has("enclosing_symbol"));
        assert_eq!(intro.body, "intro\n# C#\n");
        let matched = session.call_tool(
            "read_content",
            json!({
                "absolute_file_path": path, "mode": "semantic", "pattern": "## B"
            }),
        );
        assert_eq!(matched.field("span"), "10-14");
        assert_eq!(matched.field("enclosing_symbol"), "## B");
        assert_eq!(matched.body, lines(source, 10, 14));
    }

    let inline = ws.write_text(
        "inline.md",
        "# First\n```inline``` code span on a line\n## Second\nbody\n",
    );
    let outline = session.call_tool("get_overview", json!({"absolute_file_path": inline}));
    assert_eq!(outline.field("outline_status"), "ok");
    assert_eq!(outline.body, "1-4 h1 - First\n3-4 h2 - Second\n");
    for bad in [
        json!([0, 1]),
        json!([3, 2]),
        json!([1, 2, "unknown"]),
        json!([1, 2, null]),
        json!([1]),
        json!([true, 2]),
        json!([2, 3, "added", 1]),
        json!([]),
        json!("bad"),
    ] {
        session.call_tool_invalid_params(
            "get_overview",
            json!({
                "absolute_file_path": inline, "changed_lines": [bad]
            }),
        );
    }
    session.close_and_wait();
}

#[test]
fn test_navigation_fallbacks_and_deep_ast() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_LINE_LENGTH", "3")]);
    let large = format!("// {}\nlast", "a".repeat(2 * 1024 * 1024));
    for (file, text, reason) in [
        ("source.py", "def bad(:\n    pass\n", "syntax_error"),
        ("source.other", "NOTE a\nb\nc\nd\n", "unsupported_language"),
        ("source.rs", large.as_str(), "size_limit"),
    ] {
        let path = ws.write_text(file, text);
        let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
        let state = if reason == "unsupported_language" {
            reason
        } else {
            "parse_failed"
        };
        assert_eq!(overview.field("outline_status"), state);
        assert_eq!(overview.field("fallback"), reason);
        assert_eq!(overview.field("text_fallback"), "true");
        assert_eq!(overview.usize_field("threshold"), 3);
        assert!(overview.usize_field("long_lines") > 0);
        if file == "source.py" {
            assert!(overview.body.contains("def bad"));
        }
        let window = session.call_tool(
            "read_enclosing",
            json!({
                "absolute_file_path": path, "line": 2, "context_lines": 1
            }),
        );
        assert_eq!(window.field("mode"), "context_window");
        assert_eq!(window.field("fallback"), reason);
        assert_eq!(window.body, lines(text, 2, 2));
    }
    let notes = ws.write_text(
        "notes.txt",
        "TODO: Section One\nsome text\n\nFIXME: Section Two\nmore text\n",
    );
    let fallback = session.call_tool(
        "get_overview",
        json!({
            "absolute_file_path": notes, "changed_lines": [[1, 2, "modified"]]
        }),
    );
    assert_eq!(fallback.field("outline_status"), "unsupported_language");
    assert_eq!(fallback.field("fallback"), "unsupported_language");
    assert_eq!(fallback.field("text_fallback"), "true");
    assert_eq!(fallback.usize_field("changed_symbols"), 1);
    assert_eq!(
        fallback.body,
        "1-1 text modified TODO: Section One\n4-4 text - FIXME: Section Two\n"
    );

    for (name, data, hint) in [
        ("image.png", b"\x89PNG\r\n\x1a\n".as_slice(), "signature"),
        ("unknown.bin", b"hello\x00world".as_slice(), "ambiguous_nul"),
        ("source.rs", b"GIF89a".as_slice(), "signature"),
    ] {
        let path = ws.write_bytes(name, data);
        let mut args = json!({"absolute_file_path": path});
        if name != "source.rs" {
            args["changed_lines"] = json!([[1, 5]]);
        }
        let overview = session.call_tool("get_overview", args);
        assert_eq!(overview.field("scope"), "sample");
        assert_eq!(overview.field("is_binary"), "true");
        assert_eq!(overview.field("binary_hint"), hint);
        assert!(!overview.has("content_hash"));
        assert!(!overview.has("changed_symbols"));
        assert!(overview.body.is_empty());
        session.call_tool_invalid_params(
            "get_overview",
            json!({
                "absolute_file_path": path, "changed_lines": [[5, 1]]
            }),
        );
    }

    let rust = ws.write_text("source.rs", "fn ok() {}\n");
    let ok = session.call_tool(
        "read_enclosing",
        json!({"absolute_file_path": rust, "line": 1}),
    );
    assert_eq!(ok.field("enclosing_symbol"), "fn ok()");
    let deep = format!(
        "const f = () => {{\nreturn {}x{};\n}};\n",
        "(".repeat(4000),
        ")".repeat(4000)
    );
    let path = ws.write_text("deep.js", &deep);
    let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
    assert_eq!(overview.field("outline_status"), "ok");
    let mut args = json!({"absolute_file_path": path, "line": 2});
    let (first, full) = collect_pages(
        &mut session,
        "read_enclosing",
        &mut args,
        DEFAULT_WIRE_LIMIT,
    );
    assert_eq!(first.field("enclosing_symbol"), "const f()");
    assert_eq!(args["continuation"], first.field("continuation"));
    assert_eq!(full, deep);
    session.close_and_wait();

    let mut disabled =
        McpSession::spawn_with_env(&ws, &[("LARGEFILE_ENABLE_TREE_SITTER", "false")]);
    let overview = disabled.call_tool("get_overview", json!({"absolute_file_path": rust}));
    assert_eq!(overview.field("fallback"), "disabled");
    assert!(overview.body.contains("fn ok"));
    let semantic = disabled.call_tool(
        "read_content",
        json!({"absolute_file_path": rust, "mode": "semantic"}),
    );
    assert_eq!(semantic.field("fallback"), "disabled");
    assert_eq!(semantic.field("mode"), "context_window");
    assert_eq!(semantic.body, "fn ok() {}\n");
    disabled.close_and_wait();
}

#[test]
fn test_navigation_nesting_unnamed_and_type_outlines() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    ws.write_text("relative.py", "def ok():\n    pass\n");
    assert!(ws.root().join("relative.py").is_file());
    let error = session
        .call_tool_invalid_params("get_overview", json!({"absolute_file_path": "relative.py"}));
    assert!(error.contains("absolute path"), "{error}");

    let header = ws.write_text("api.H", HEADER);
    let overview = session.call_tool("get_overview", json!({"absolute_file_path": header}));
    assert_eq!(overview.field("outline_status"), "ok");
    assert_eq!(
        overview.body,
        "1-1 typedef - typedef Count\n2-2 function - title()\n4-6 function - f()\n"
    );
    let function = session.call_tool(
        "read_enclosing",
        json!({"absolute_file_path": header, "line": 4}),
    );
    assert_eq!(function.field("enclosing_symbol"), "f()");
    assert_eq!(function.field("span"), "4-6");
    let prototype = session.call_tool(
        "read_enclosing",
        json!({
            "absolute_file_path": header, "line": 2, "context_lines": 1
        }),
    );
    assert_eq!(prototype.field("fallback"), "top_level");
    assert_eq!(prototype.body, "const char *title(void);\n");
    for mut invalid in [
        json!({"line": 0}),
        json!({"line": 7}),
        json!({"line": 1, "depth": 0}),
        json!({"line": 1, "context_lines": 0}),
    ] {
        invalid["absolute_file_path"] = json!(header);
        assert!(!session.call_tool_err("read_enclosing", invalid).is_empty());
    }
    assert!(
        !session
            .read_error(&header, json!({"mode": {"semantic": null}}))
            .is_empty()
    );
    assert!(
        session
            .read_error(&header, json!({"mode": "semantic", "pattern": "missing"}))
            .contains("not found")
    );

    let script = ws.write_text("member.kts", SCRIPT);
    let outline = session.call_tool("get_overview", json!({"absolute_file_path": script}));
    assert!(outline.body.contains("interface Shape"));
    assert!(outline.body.contains("property width"));
    assert!(!outline.body.contains("local"));
    for (depth, label) in [(1, "fun area()"), (2, "interface Shape")] {
        let enclosing = session.call_tool(
            "read_enclosing",
            json!({
                "absolute_file_path": script, "line": 4, "depth": depth
            }),
        );
        assert_eq!(enclosing.field("enclosing_symbol"), label);
    }

    for (file, source, line, chain, expected) in [
        (
            "local.cpp",
            "namespace {\n int local() {\n return 0;\n }\n}\n",
            3,
            &[("local()", 2, 4), ("namespace", 1, 5)][..],
            "2-4 function - local()\n",
        ),
        (
            "default.ts",
            "export default class {\n  go() {\n    return true;\n  }\n}\n",
            3,
            &[("def go()", 2, 4), ("class", 1, 5)][..],
            "2-4 method - def go()\n",
        ),
        (
            "point.c",
            "typedef struct {\n int x;\n} Point;\n",
            2,
            &[("struct", 1, 3), ("typedef Point", 1, 3)][..],
            "1-3 typedef - typedef Point\n",
        ),
        (
            "callback.c",
            "typedef void (*handler)(\n int x\n);\n",
            2,
            &[("typedef", 1, 3)][..],
            "",
        ),
        (
            "factory.c",
            "int (*choose(void))(int) {\n return 0;\n}\n",
            2,
            &[("()", 1, 3)][..],
            "",
        ),
    ] {
        let path = ws.write_text(file, source);
        let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
        assert_eq!(overview.field("outline_status"), "ok", "{file}");
        assert_eq!(overview.body, expected, "{file}");
        for (index, &(label, first, last)) in chain.iter().enumerate() {
            let enclosing = session.call_tool(
                "read_enclosing",
                json!({
                    "absolute_file_path": path, "line": line, "depth": index + 1
                }),
            );
            assert_eq!(enclosing.field("enclosing_symbol"), label, "{file}");
            assert_eq!(enclosing.field("span"), format!("{first}-{last}"));
            assert_eq!(enclosing.body, lines(source, first, last));
            if index == 0 {
                let semantic = session.call_tool(
                    "read_content",
                    json!({
                        "absolute_file_path": path, "mode": "semantic", "offset": line
                    }),
                );
                assert_eq!(semantic.field("enclosing_symbol"), label);
                assert_eq!(semantic.field("span"), enclosing.field("span"));
                assert_eq!(semantic.body, enclosing.body);
            }
        }
    }

    let rust = concat!(
        "enum Color {\n    Red,\n    Blue,\n}\n\n",
        "trait Runner {\n    fn run(&self) {}\n}\n\n",
        "struct Worker;\n\nimpl Runner for Worker {\n    fn run(&self) {}\n}\n"
    );
    let go = concat!(
        "package demo\n\ntype Runner interface {\n    Run() error\n}\n\n",
        "type Box[T any] struct {\n    Value T\n}\n\n",
        "func (b *Box[T]) Run() error {\n    return nil\n}\n"
    );
    for (file, source, rows) in [
        (
            "types.rs",
            rust,
            concat!(
                "1-4 enum - enum Color\n6-8 trait - trait Runner\n7-7 function - fn run()\n",
                "10-10 struct - struct Worker\n12-14 impl - impl block\n13-13 function - fn run()\n"
            ),
        ),
        (
            "types.go",
            go,
            "3-5 interface - interface Runner\n7-9 struct - struct Box\n11-13 method - Run()\n",
        ),
    ] {
        let path = ws.write_text(file, source);
        let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
        assert_eq!(overview.field("outline_status"), "ok");
        assert_eq!(overview.body, rows);
    }
    for (file, source, line, depth, label, first, last) in [
        ("types.rs", rust, 2, 1, "enum Color", 1, 4),
        ("types.rs", rust, 7, 2, "trait Runner", 6, 8),
        ("types.rs", rust, 13, 2, "impl block", 12, 14),
        ("types.go", go, 4, 1, "interface Runner", 3, 5),
        ("types.go", go, 8, 1, "struct Box", 7, 9),
        ("types.go", go, 12, 1, "Run()", 11, 13),
    ] {
        let enclosing = session.call_tool(
            "read_enclosing",
            json!({
                "absolute_file_path": ws.path(file), "line": line, "depth": depth
            }),
        );
        assert_eq!(enclosing.field("enclosing_symbol"), label);
        assert_eq!(enclosing.field("span"), format!("{first}-{last}"));
        assert_eq!(enclosing.body, lines(source, first, last));
    }
    session.close_and_wait();
}

fn assert_bad_cursor(session: &mut McpSession, tool: &str, args: Value) {
    let error = session.call_tool_err(tool, args);
    assert!(error.contains("continuation"), "{tool}: {error}");
    assert!(!error.contains("fast=false"), "{tool}: {error}");
}

#[test]
fn test_navigation_continuations_encoding_warnings_and_window_metadata() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "940")]);
    let mut text = String::from("class Outer:\n");
    let mut outline = String::from("1-143 class - class Outer\n");
    for i in 0..70 {
        writeln!(text, "    def f{i}(self):\n        return '文🙂'").unwrap();
        writeln!(outline, "{}-{} function - def f{i}()", 2 * i + 2, 2 * i + 3).unwrap();
    }
    let huge = format!(
        "    def huge(self):\n        return '{}'\n",
        "🙂".repeat(500)
    );
    text.push_str(&huge);
    outline.push_str("142-143 function - def huge()\n");
    let path = ws.write_text("m.py", &text);
    let tools = session.list_tools();
    for (name, mut request, key, changed, expected) in [
        (
            "get_overview",
            json!({}),
            "changed_lines",
            json!([[1, 1]]),
            &outline,
        ),
        (
            "read_enclosing",
            json!({"line": 3, "depth": 2}),
            "depth",
            json!(1),
            &text,
        ),
        (
            "read_content",
            json!({"mode": "semantic", "offset": 143}),
            "offset",
            json!(5),
            &huge,
        ),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let schema = &tool["inputSchema"]["properties"];
        assert!(schema.get("continuation").is_some());
        if name == "read_content" {
            assert!(
                schema["mode"]["enum"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("semantic"))
            );
        }
        request["absolute_file_path"] = json!(path);
        let (first, all) = collect_pages(&mut session, name, &mut request, 940);
        assert!(first.has("continuation"));
        assert_eq!(first.field("content_hash"), sha256_hex(text.as_bytes()));
        assert_eq!(&all, expected, "{name}");
        match name {
            "get_overview" => assert_eq!(first.usize_field("symbols"), 72),
            "read_enclosing" => {
                assert_eq!(first.field("enclosing_symbol"), "class Outer");
                assert_window(&first, 1);
            }
            "read_content" => {
                assert_eq!(first.field("enclosing_symbol"), "def huge()");
                assert_window(&first, 142);
            }
            _ => unreachable!(),
        }
        let mut altered = request.clone();
        altered["encoding"] = json!("utf8");
        assert_bad_cursor(&mut session, name, altered);
        let mut altered = request.clone();
        altered[key] = changed;
        assert_bad_cursor(&mut session, name, altered);
        let mut tampered = request.clone();
        tampered["continuation"] = json!(format!("{}x", request["continuation"].as_str().unwrap()));
        assert_bad_cursor(&mut session, name, tampered);
        ws.write_text("m.py", &text.replace("Outer", "Other"));
        assert_bad_cursor(&mut session, name, request.clone());
        ws.write_text("m.py", &text);
        fs::rename(&path, ws.path(format!("rotated-{name}"))).unwrap();
        ws.write_text("m.py", &text);
        assert_bad_cursor(&mut session, name, request);
    }

    let latin = ws.write_bytes("latin.py", b"def greet():\n    return 'caf\xe9'\n");
    let plain = ws.write_bytes("latin.txt", b"caf\xe9 line\n");
    for (tool, mut args, path, expected) in [
        (
            "get_overview",
            json!({}),
            &latin,
            "1-2 function - def greet()\n",
        ),
        (
            "read_enclosing",
            json!({"line": 2}),
            &latin,
            "def greet():\n    return 'café'\n",
        ),
        (
            "read_content",
            json!({"mode": "semantic", "offset": 1}),
            &latin,
            "def greet():\n    return 'café'\n",
        ),
        ("read_enclosing", json!({"line": 1}), &plain, "café line\n"),
    ] {
        args["absolute_file_path"] = json!(path);
        let reply = session.call_tool_with_limit(tool, args, 940);
        assert_eq!(reply.field("encoding"), "windows-1252");
        assert_eq!(reply.field("encoding_warning"), "inferred-read-only");
        assert_eq!(reply.field("content_hash"), sha256_file(path));
        assert_eq!(reply.body, expected);
        if path == &plain {
            assert_eq!(reply.field("mode"), "context_window");
        } else if tool == "read_content" {
            assert_eq!(reply.field("mode"), "semantic");
        } else if tool == "read_enclosing" {
            assert_eq!(reply.field("mode"), "enclosing");
        }
    }

    for (path, offset, count) in [(latin, 50, 2), (ws.write_text("empty.py", ""), 1, 0)] {
        let error = session.read_error(&path, json!({"mode": "semantic", "offset": offset}));
        assert!(
            error.contains(&format!(
                "Line {offset} is beyond end of file ({count} lines)"
            )),
            "{error}"
        );
        assert!(!error.contains("lines_returned=-"));
    }
    let mut short = String::new();
    for n in 1..=50 {
        writeln!(short, "line {n}").unwrap();
    }
    let path = ws.write_text("window.txt", &short);
    let window = session.call_tool_with_limit(
        "read_content",
        json!({
            "absolute_file_path": path, "mode": "semantic", "offset": 25
        }),
        940,
    );
    assert_eq!(window.field("mode"), "context_window");
    assert_eq!(window.field("fallback"), "unsupported_language");
    assert_eq!(window.field("span"), "15-35");
    assert_eq!(window.usize_field("total_lines"), 50);
    assert_eq!(window.usize_field("lines_returned"), 21);
    assert_eq!(window.body, lines(&short, 15, 35));
    assert_window(&window, 15);

    let mut wide = String::from("# preamble\ndef big():\n");
    let padding = "x".repeat(60);
    for i in 3..=50 {
        writeln!(wide, "    value = {i} # {padding}").unwrap();
    }
    let code = ws.write_text("wide.py", &wide);
    let plain = ws.write_text("wide.txt", &wide);
    for (tool, mut args, mode, first, last) in [
        (
            "read_content",
            json!({"absolute_file_path": code, "mode": "semantic", "offset": 25}),
            "semantic",
            2,
            50,
        ),
        (
            "read_content",
            json!({"absolute_file_path": plain, "mode": "semantic", "offset": 25}),
            "context_window",
            15,
            35,
        ),
        (
            "read_enclosing",
            json!({"absolute_file_path": plain, "line": 25}),
            "context_window",
            5,
            44,
        ),
    ] {
        let (page, all) = collect_pages(&mut session, tool, &mut args, 940);
        assert_eq!(page.field("mode"), mode);
        assert_eq!(page.field("span"), format!("{first}-{last}"));
        assert!(page.has("continuation"));
        assert!(page.usize_field("lines_returned") > 1);
        assert!(page.usize_field("end_line") < last);
        assert_window(&page, first);
        assert_eq!(all, lines(&wide, first, last));
    }
    session.close_and_wait();
}

fn single_hit(reply: &ToolReply) -> (usize, usize, &str) {
    assert_eq!(reply.field("scope"), "complete");
    assert_eq!(reply.usize_field("total_matches"), 1);
    assert_eq!(reply.usize_field("shown"), 1);
    let mut hits = reply.body.lines().filter_map(|row| {
        let (location, snippet) = row.split_once(' ')?;
        let (line, col) = location.split_once(':')?;
        Some((line.parse().ok()?, col.parse().ok()?, snippet))
    });
    let hit = hits.next().expect("missing line:column hit");
    assert!(hits.next().is_none());
    hit
}

#[test]
fn test_large_generated_js_outline_and_post_2mib_multiline_scan() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let ts = common::test_data_path("typescript/vscode-extension.ts");
    let raw = fs::read_to_string(&ts).unwrap();
    let hash = sha256_hex(raw.as_bytes());
    let source = raw.replace("\r\n", "\n");
    let result = session.call_tool(
        "search",
        json!({
            "paths": [ts], "mode": "literal", "pattern": "function wrap", "context_lines": 3
        }),
    );
    let (line, column, snippet) = single_hit(&result);
    assert_eq!((line, column), (45, 4));
    assert_eq!(snippet, source.lines().nth(line - 1).unwrap());
    for n in (line - 3..line).chain(line + 1..=line + 3) {
        let context = format!("{n}- {}", source.lines().nth(n - 1).unwrap());
        assert!(result.body.lines().any(|row| row == context), "{context:?}");
    }
    let read = session.call_tool(
        "read_content",
        json!({
            "absolute_file_path": ts, "offset": line, "limit": 5
        }),
    );
    let enclosing = session.call_tool(
        "read_enclosing",
        json!({"absolute_file_path": ts, "line": line}),
    );
    assert_eq!(read.body, lines(&source, line, line + 4));
    assert_eq!(enclosing.field("enclosing_symbol"), "function wrap()");
    assert_eq!(enclosing.field("span"), "45-56");
    assert_eq!(enclosing.body, lines(&source, line, 56));
    for reply in [&read, &enclosing] {
        assert_eq!(reply.body.lines().next(), Some(snippet));
        assert_eq!(reply.field("content_hash"), hash);
        assert_window(reply, line);
    }

    let mut js = String::new();
    let mut expected = String::new();
    let padding = "x".repeat(896);
    for i in 0..600 {
        writeln!(
            js,
            "function fn_{i:04}() {{\n  // {padding}\n  return {i};\n}}"
        )
        .unwrap();
        writeln!(
            expected,
            "{}-{} function - function fn_{i:04}()",
            4 * i + 1,
            4 * i + 4
        )
        .unwrap();
    }
    assert!(js.len() > 500 * 1024);
    let path = ws.write_text("generated.js", &js);
    let mut args = json!({"absolute_file_path": path});
    let (overview, rows) =
        collect_pages(&mut session, "get_overview", &mut args, DEFAULT_WIRE_LIMIT);
    assert_eq!(overview.field("outline_status"), "ok");
    assert_eq!(overview.usize_field("symbols"), 600);
    assert_eq!(overview.usize_field("line_count"), 2400);
    assert_eq!(overview.usize_field("file_size"), js.len());
    assert_eq!(overview.field("content_hash"), sha256_hex(js.as_bytes()));
    assert!(overview.has("continuation"));
    assert_eq!(rows, expected);
    let result = session.call_tool(
        "search",
        json!({
            "paths": [path], "mode": "literal", "pattern": "function fn_0599", "max_results": 10
        }),
    );
    assert_eq!(single_hit(&result), (2397, 1, "function fn_0599() {"));

    let marker = "POST_2MIB_TARGET = 42";
    let target = 56_001;
    let mut source = String::new();
    for n in 1..=60_000 {
        if n == target {
            assert!(source.len() > 22 * 1024 * 1024 / 10);
            writeln!(source, "{marker}").unwrap();
        } else if n == 58_000 {
            writeln!(source, "#{}", "x".repeat(1499)).unwrap();
        } else {
            writeln!(source, "# row {n:05} 0123456789012345678901234567890").unwrap();
        }
    }
    let path = ws.write_text("large.py", &source);
    let hash = sha256_hex(source.as_bytes());
    let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
    assert_eq!(overview.field("outline_status"), "parse_failed");
    assert_eq!(overview.field("fallback"), "size_limit");
    assert_eq!(overview.field("scope"), "complete");
    assert_eq!(overview.usize_field("total_lines"), 60_000);
    assert_eq!(overview.usize_field("line_count"), 60_000);
    assert_eq!(overview.usize_field("file_size"), source.len());
    assert_eq!(overview.field("content_hash"), hash);
    assert_eq!(overview.field("has_long_lines"), "true");
    assert_eq!(overview.usize_field("long_lines"), 1);
    assert_eq!(overview.usize_field("max_length"), 1500);
    let result = session.call_tool(
        "search",
        json!({
            "paths": [path], "mode": "literal", "pattern": marker
        }),
    );
    assert_eq!(single_hit(&result), (target, 1, marker));
    let window = session.call_tool(
        "read_content",
        json!({
            "absolute_file_path": path, "mode": "semantic", "pattern": marker
        }),
    );
    assert_eq!(window.field("fallback"), "size_limit");
    assert_eq!(window.field("mode"), "context_window");
    assert_eq!(window.field("content_hash"), hash);
    assert_eq!(window.usize_field("match_line"), target);
    assert_eq!(window.usize_field("total_lines"), 60_000);
    assert_eq!(window.field("span"), "55991-56011");
    assert_window(&window, target - 10);
    assert_eq!(window.body, lines(&source, target - 10, target + 10));
    session.close_and_wait();
}
