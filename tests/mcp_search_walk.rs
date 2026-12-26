mod common;

use std::{
    fmt::Write as _,
    fs::{self, File},
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use common::{
    DEFAULT_WIRE_LIMIT, McpSession, TestWorkspace, ToolReply, parse_find_files_rel_paths,
    parse_list_directory_entries, parse_list_directory_names,
};
use serde_json::{Value, json};

const PATTERN: &str = "max_dir_search_files|LARGEFILE_MAX_DIR_SEARCH_FILES";

fn with(args: &Value, changes: Value) -> Value {
    let mut args = args.clone();
    for (key, value) in changes.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

fn assert_complete(reply: &ToolReply, shown: usize) {
    assert_eq!(reply.field("scope"), "complete", "{}", reply.header);
    assert_eq!(reply.field("delivery"), "complete", "{}", reply.header);
    assert_eq!(reply.usize_field("shown"), shown, "{}", reply.header);
    assert!(!reply.has("continuation"), "{}", reply.header);
}

#[test]
fn test_search_schema_and_validation() {
    let ws = TestWorkspace::new();
    let mut server = McpSession::spawn(&ws);
    let tools = server.list_tools();
    let schema =
        |name: &str| &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
    assert!(!tools.iter().any(|tool| tool["name"] == "search_directory"));
    for name in ["search", "search_content", "list_directory", "find_files"] {
        assert_eq!(schema(name)["additionalProperties"], false, "{name}");
    }
    for (name, required) in [
        ("search", &["paths", "pattern", "mode"][..]),
        ("search_content", &["absolute_file_path", "pattern"][..]),
    ] {
        let fields = schema(name)["required"].as_array().unwrap();
        assert_eq!(fields.len(), required.len());
        for field in required {
            assert!(fields.contains(&json!(field)), "{name} requires {field}");
        }
    }
    assert!(
        schema("search_content")["properties"]
            .get("fuzzy")
            .is_none()
    );
    let fields = &schema("search")["properties"];
    assert_eq!(fields["mode"]["enum"], json!(["literal", "regex"]));
    for field in ["continuation", "locations_only", "count_only"] {
        assert!(fields.get(field).is_some(), "{field}");
    }
    for name in ["search", "search_content"] {
        let props = &schema(name)["properties"];
        assert_eq!(props["context_lines"]["minimum"], 0, "{name}");
        assert_eq!(props["context_lines"]["maximum"], 50, "{name}");
        assert_eq!(props["max_results"]["minimum"], 1, "{name}");
        assert_eq!(props["max_results"]["maximum"], 500, "{name}");
    }
    assert_eq!(
        schema("find_files")["properties"]["max_results"]["minimum"],
        1
    );
    assert_eq!(
        schema("find_files")["properties"]["max_results"]["maximum"],
        500
    );
    assert_eq!(
        schema("list_directory")["properties"]["max_entries"]["minimum"],
        1
    );
    assert_eq!(
        schema("list_directory")["properties"]["max_entries"]["maximum"],
        1000
    );

    let dir = ws.path("empty");
    fs::create_dir(&dir).unwrap();
    let mut args = json!({"paths":[dir], "pattern":"x"});
    server.call_tool_invalid_params("search", args.clone());
    args["mode"] = json!("regex");
    for bad in [
        json!({"mode":"auto"}),
        json!({"mode":{"regex":null}}),
        json!({"mode":{"literal":null}}),
        json!({"paths":[]}),
        json!({"paths":[dir, "a"]}),
        json!({"paths":[""]}),
        json!({"paths":dir}),
        json!({"pattern":"["}),
        json!({"pattern":"(?=abc)"}),
        json!({"pattern":""}),
        json!({"fuzzy":false}),
        json!({"fuzzy":true}),
        json!({"count_only":true, "locations_only":true}),
        json!({"invert":null}),
        json!({"continuation":"bad"}),
    ] {
        server.call_tool_invalid_params("search", with(&args, bad));
    }
    let relative =
        server.call_tool_invalid_params("search", with(&args, json!({"paths":["some/dir"]})));
    assert!(relative.contains("Supply absolute paths"), "{relative}");
    let empty = server.call_tool("search", args.clone());
    assert_complete(&empty, 0);
    assert_eq!(empty.field("total_matches"), "0");
    assert_eq!(empty.field("files_searched"), "0");
    assert!(empty.body.is_empty());

    let file = ws.write_text("sample.txt", "hello world\n");
    let file_search = json!({"paths":[file], "pattern":"hello", "mode":"literal"});
    let legacy = json!({"absolute_file_path":file, "pattern":"hello", "regex":true});
    let find = json!({"absolute_dir_path":dir, "pattern":"*"});
    let find_sample = json!({"absolute_dir_path":ws.root(), "pattern":"sample.txt"});
    let list = json!({"absolute_dir_path":dir});
    for (tool, base) in [("search", &file_search), ("search_content", &legacy)] {
        for n in [0, 50] {
            let ok = server.call_tool(tool, with(base, json!({"context_lines":n})));
            assert_complete(&ok, 1);
            assert_eq!(ok.field("total_matches"), "1");
        }
    }
    for (tool, base) in [("search", &args), ("search_content", &legacy)] {
        let msg = server.call_tool_invalid_params(tool, with(base, json!({"pattern":"[unclosed"})));
        assert!(
            msg.contains("Invalid or unsupported expression") && msg.contains("[unclosed"),
            "{msg}"
        );
        for n in [-1, 51] {
            server.call_tool_invalid_params(tool, with(base, json!({"context_lines":n})));
        }
    }
    for (tool, base) in [
        ("search", &file_search),
        ("search_content", &legacy),
        ("find_files", &find_sample),
    ] {
        for n in [1, 500] {
            let ok = server.call_tool(tool, with(base, json!({"max_results":n})));
            assert_complete(&ok, 1);
            assert_eq!(ok.field("total_matches"), "1");
        }
    }
    for (tool, base) in [
        ("search", &args),
        ("search_content", &legacy),
        ("find_files", &find),
    ] {
        for n in [0, -5, 501] {
            server.call_tool_invalid_params(tool, with(base, json!({"max_results":n})));
        }
    }
    let list_ok_min = server.call_tool("list_directory", with(&list, json!({"max_entries":1})));
    assert_complete(&list_ok_min, 0);
    let list_ok_max = server.call_tool(
        "list_directory",
        json!({"absolute_dir_path":ws.root(), "max_entries":1000}),
    );
    assert_complete(&list_ok_max, 2);
    for n in [0, -5, 1001] {
        server.call_tool_invalid_params("list_directory", with(&list, json!({"max_entries":n})));
    }
    for (tool, base) in [("list_directory", list), ("find_files", find)] {
        for n in [0, -1] {
            server.call_tool_invalid_params(tool, with(&base, json!({"max_depth":n})));
        }
        let msg = server
            .call_tool_invalid_params(tool, with(&base, json!({"absolute_dir_path":"some/dir"})));
        assert!(msg.contains("Supply absolute paths"), "{msg}");
        let msg =
            server.call_tool_invalid_params(tool, with(&base, json!({"absolute_dir_path":file})));
        assert!(msg.contains("Supply an absolute directory path"), "{msg}");
        let missing = server.call_tool(
            tool,
            with(&base, json!({"absolute_dir_path":ws.path("gone")})),
        );
        assert_eq!(missing.field("scope"), "incomplete");
        assert_eq!(missing.field("shown"), "0");
        assert_eq!(missing.field("absent"), "1");
        assert_eq!(missing.field("issue"), "absent");
        assert!(missing.body.is_empty());
        let empty = server.call_tool(tool, base);
        assert_complete(&empty, 0);
        assert!(empty.body.is_empty());
    }
    ws.write_text("empty/populated", "text");
    server.call_tool_invalid_params("search", with(&args, json!({"pattern":"["})));
    let no_match = server.call_tool("search", with(&args, json!({"pattern":"zzz"})));
    assert_eq!(no_match.field("total_matches"), "0");
    assert_eq!(no_match.field("files_searched"), "1");
    assert!(no_match.body.is_empty());
    server.close_and_wait();
}

#[test]
fn test_search_content_deprecated_alias() {
    let ws = TestWorkspace::new();
    let target = ws.write_text(
        "sample.txt",
        "line 1\nalpha hit\nline 3\nALPHA second\nline 5\nbeta\n",
    );
    let mut server = McpSession::spawn(&ws);
    let direct = json!({"paths":[target], "pattern":"alpha", "mode":"literal"});
    let alias = json!({"absolute_file_path":target, "pattern":"alpha"});
    let reference = server.call_tool("search", direct.clone());
    assert_complete(&reference, 2);
    assert!(reference.body.contains("1- line 1\n2:1 alpha hit"));
    for extra in [json!({}), json!({"regex":false}), json!({"fuzzy":false})] {
        let actual = server.call_tool("search_content", with(&alias, extra));
        assert_eq!(actual.status, reference.status);
        assert_eq!(actual.body, reference.body);
    }
    let expression = with(&alias, json!({"pattern":r"ALPHA\s+\w+"}));
    for args in [
        expression.clone(),
        with(&expression, json!({"regex":false})),
    ] {
        let literal = server.call_tool("search_content", args);
        assert_eq!(literal.field("total_matches"), "0");
        assert!(literal.body.is_empty());
    }
    let regex = server.call_tool(
        "search_content",
        with(
            &expression,
            json!({
                "regex":true, "case_sensitive":true, "context_lines":0
            }),
        ),
    );
    assert_eq!(regex.field("total_matches"), "1");
    assert_eq!(regex.body, "[1] \"sample.txt\"\n4:1 ALPHA second");

    ws.write_text(".gitignore", "*.log\n");
    for name in [".hidden.log", ".hidden", "ignored.log"] {
        let log = ws.write_text(name, "ERROR boom\n");
        let result = server.call_tool(
            "search_content",
            json!({"absolute_file_path":log, "pattern":"ERROR"}),
        );
        assert_eq!(result.field("total_matches"), "1");
        assert_eq!(result.body, format!("[1] {name:?}\n1:1 ERROR boom"));
    }

    let counts = server.call_tool(
        "search_content",
        with(&alias, json!({"count_only":true, "invert":true})),
    );
    assert_eq!(counts.field("total_matches"), "4");
    assert_eq!(counts.body, "[1] \"sample.txt\" matches=4");
    let locations = server.call_tool(
        "search_content",
        with(&alias, json!({"locations_only":true})),
    );
    assert_eq!(locations.body, "[1] \"sample.txt\"\n2:1\n4:1");

    let options = json!({"max_results":1, "context_lines":0});
    let pages = with(&alias, options.clone());
    let direct_pages = with(&direct, options);
    let first = server.call_tool("search_content", pages.clone());
    assert_eq!(first.field("shown"), "1");
    assert_eq!(first.body, "[1] \"sample.txt\"\n2:1 alpha hit");
    let cursor = json!({"continuation":first.field("continuation")});
    let resume = with(&pages, cursor.clone());
    let last = server.call_tool("search_content", resume.clone());
    assert_eq!(last.field("shown"), "1");
    assert_eq!(last.field("scope"), "suffix");
    assert!(!last.has("continuation"));
    assert_eq!(last.body, "[1] \"sample.txt\"\n4:1 ALPHA second");
    for changed in [
        json!({"pattern":"other"}),
        json!({"regex":true}),
        json!({"max_results":2}),
    ] {
        server.call_tool_invalid_params("search_content", with(&resume, changed));
    }
    // The alias includes hidden files and disables ignore rules. Direct defaults differ.
    server.call_tool_invalid_params("search", with(&direct_pages, cursor));
    let first = server.call_tool("search", direct_pages);
    server.call_tool_invalid_params(
        "search_content",
        with(&pages, json!({"continuation":first.field("continuation")})),
    );

    for bad in [
        json!({"fuzzy":true}),
        json!({"fuzzy":null}),
        json!({"absolute_file_path":"sample.txt"}),
        json!({"extra":1}),
        json!({"count_only":true, "locations_only":true}),
    ] {
        server.call_tool_invalid_params("search_content", with(&alias, bad));
    }
    let directory = server.call_tool_invalid_params(
        "search_content",
        with(&alias, json!({"absolute_file_path":ws.root()})),
    );
    assert!(
        directory.contains("Path is a directory. Use search for directory searches"),
        "{directory}"
    );
    server.close_and_wait();
}

#[test]
fn test_search_coverage_streaming_and_provisional_recovery() {
    let ws = TestWorkspace::new();
    let roots = ws.seed_search_inputs();
    let args = json!({"paths":roots, "pattern":PATTERN, "mode":"regex", "max_results":4, "locations_only":true});
    for (cap, matches, unchecked) in [
        ("10000", "7", None),
        ("2", "4", Some("2")),
        ("4", "7", Some("3")),
    ] {
        let mut server =
            McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_DIR_SEARCH_FILES", cap)]);
        let first = server.call_tool("search", args.clone());
        assert_eq!(first.field("shown"), "4");
        assert!(
            first.body.contains("[1] \"config.py\"\n120:")
                && first.body.contains("[1] \"tools.py\"\n1414:")
        );
        assert!(!first.body.contains(PATTERN) && !first.body.contains("[2]"));
        if let Some(root) = unchecked {
            assert_eq!(first.field("scope"), "incomplete");
            assert_eq!(first.field("reason"), "file_limit");
            assert_eq!(first.field("observed_matches"), matches);
            assert!(!first.has("total_matches"));
            assert_eq!(first.field("unchecked_root"), root);
        } else {
            assert_eq!(first.field("scope"), "complete");
            assert_eq!(first.field("total_matches"), matches);
        }
        let retry = with(&args, json!({"continuation":first.field("continuation")}));
        server.call_tool_invalid_params("search", with(&retry, json!({"pattern":"x"})));
        let second = server.call_tool("search", retry);
        assert_eq!(second.field("shown"), "3");
        assert!(second.body.contains("[2]") && second.body.contains("321:"));
        assert!(!second.body.contains("[1]"));
        if let Some(token) = second.get("continuation") {
            let tail = server.call_tool("search", with(&args, json!({"continuation":token})));
            assert!(tail.body.is_empty() && !tail.has("continuation"));
        }
        let literal = server.call_tool("search", with(&args, json!({"mode":"literal"})));
        assert_eq!(literal.field("shown"), "0");
        server.close_and_wait();
    }

    ws.write_text("context/multi.txt", "before\nmatch_target\nafter\n");
    let mut server = McpSession::spawn(&ws);
    let context = json!({"paths":[ws.path("context")], "pattern":"^match_.*", "mode":"regex"});
    let around = server.call_tool("search", with(&context, json!({"context_lines":1})));
    assert_eq!(
        around.body,
        "[1] \"multi.txt\"\n1- before\n2:1 match_target\n3- after"
    );
    let inverted = server.call_tool("search", with(&context, json!({"invert":true})));
    assert_eq!(inverted.field("total_matches"), "2");
    assert_eq!(inverted.body, "[1] \"multi.txt\"\n1:1 before\n3:1 after");

    let text = format!("before\r\n{}🍏A.* A.*\ra.*\na.*", "a".repeat(32768 - 10));
    let path = ws.write_text("文.txt", &text);
    let args = json!({"paths":[path], "pattern":"a.*", "mode":"literal", "max_results":1});
    let first = server.call_tool("search", args.clone());
    assert_eq!(first.field("total_matches"), "2");
    assert!(first.body.contains("🍏A.*") && first.body.contains("before"));
    assert!(first.body.contains("2:32760"));
    let bare = server.call_tool("search", with(&args, json!({"context_lines":0})));
    assert!(!bare.body.contains("before"));
    let inverse = server.call_tool("search", with(&args, json!({"invert":true})));
    assert!(inverse.body.contains("1:1 before"));
    let case = server.call_tool("search", with(&args, json!({"case_sensitive":true})));
    assert_eq!(case.field("total_matches"), "2");
    let split = server.call_tool("search", with(&args, json!({"pattern":"a🍏A."})));
    assert_eq!(split.field("total_matches"), "1");
    let modified = path.metadata().unwrap().modified().unwrap();
    let resume = with(&args, json!({"continuation":first.field("continuation")}));
    let page = server.call_tool("search", resume.clone());
    assert_eq!(page.field("shown"), "1");
    assert!(page.body.contains("3:1"));
    fs::write(&path, text.replace("before", "change")).unwrap();
    set_modified(&path, modified);
    server.call_tool_invalid_params("search", resume);

    fs::write(&path, format!("{}missing", "x".repeat(2_000_000))).unwrap();
    let partial = server.call_tool(
        "search",
        with(&args, json!({"mode":"regex", "pattern":"missing$"})),
    );
    assert_provisional(&partial, "none", 1);
    let literal = server.call_tool("search", with(&args, json!({"pattern":"missing"})));
    assert_complete(&literal, 1);
    assert_eq!(literal.field("total_matches"), "1");
    assert!(literal.body.contains("1:2000001") && literal.body.ends_with("missing"));

    fs::write(&path, format!("alpha\n{}", "x".repeat(300_000))).unwrap();
    let partial = server.call_tool(
        "search",
        with(&args, json!({"mode":"regex", "pattern":"alpha"})),
    );
    assert_provisional(&partial, "1-1", 2);
    assert_eq!(partial.field("observed_matches"), "1");
    assert!(partial.body.contains("1:1 alpha") && !partial.has("continuation"));
    server.close_and_wait();

    let mut server = McpSession::spawn_with_env(&ws, &[("LARGEFILE_TRUNCATE_LENGTH", "8000")]);
    for (hits, padding, limit) in [(2, 0, 1), (140, 128, 500), (2, 8000, 2)] {
        let row = format!("alpha{}\nfiller\nfiller\nfiller\n", "z".repeat(padding));
        let log = ws.write_text("log", &(row.repeat(hits) + &"x".repeat(300_000)));
        let args = json!({"paths":[log], "mode":"regex", "pattern":"al.ha", "context_lines":0, "max_results":limit});
        let page = server.call_tool("search", args.clone());
        assert_provisional(&page, &format!("1-{}", 4 * hits), 4 * hits + 1);
        assert_eq!(page.field("delivery"), "clipped");
        assert!(!page.has("continuation"));
        assert_eq!(page.usize_field("observed_matches"), hits);
        let shown = page.usize_field("shown");
        assert!((1..hits).contains(&shown));
        assert!(
            page.body
                .lines()
                .last()
                .unwrap()
                .starts_with(&format!("{}:1", 4 * shown - 3))
        );
        if padding == 8000 {
            assert_eq!(page.field("snippets"), "omitted");
        }
        let omitted = page.usize_field("omitted_line");
        assert_eq!(omitted, 4 * shown + 1);
        let (_, hit) = server.read_content(&log, json!({"offset":omitted, "limit":1}));
        assert!(hit.starts_with("alpha"));
        let (_, tail) = server.read_content(
            &log,
            json!({"offset":page.usize_field("restart_line"), "limit":1}),
        );
        assert!(tail.starts_with("xxx"));
        let counts = server.call_tool("search", with(&args, json!({"count_only":true})));
        assert_eq!(counts.field("delivery"), "complete");
        assert!(!counts.has("omitted_line"));
        assert!(counts.body.ends_with(&format!(" matches={hits}")));
    }
    server.close_and_wait();

    let roots = [ws.path("a"), ws.path("b")];
    let name = format!("log \u{3000}{}", "r".repeat(95));
    ws.write_text(roots[0].join(&name), "alpha\nalpha again\n");
    ws.write_text(
        roots[1].join(&name),
        &format!("filler\nalpha here\n{}", "x".repeat(300_000)),
    );
    let args = json!({"paths":roots, "mode":"regex", "pattern":"alpha", "max_results":1});
    let mut server = McpSession::spawn(&ws);
    let first = server.call_tool("search", args.clone());
    assert_eq!(first.field("observed_matches"), "3");
    assert_eq!(first.field("omitted_line"), "2");
    let page = server.call_tool(
        "search",
        with(&args, json!({"continuation":first.field("continuation")})),
    );
    assert!(page.body.contains("2:1 alpha again") && !page.has("continuation"));
    assert_eq!(page.field("observed_matches"), "2");
    assert_eq!(page.field("files_searched"), "1");
    assert_eq!(page.field("omitted_line"), "2");
    assert_eq!(page.field("restart_line"), "3");
    let counts = server.call_tool("search", with(&args, json!({"count_only":true})));
    assert_eq!(counts.field("omitted_line"), "1");
    assert!(!counts.has("continuation"));
    assert_eq!(page.field("unchecked_root"), "2");
    assert_eq!(page.json_str("unchecked"), name);
    let log = roots[page.usize_field("unchecked_root") - 1].join(page.json_str("unchecked"));
    let (_, hit) = server.read_content(
        &log,
        json!({"offset":page.usize_field("omitted_line"), "limit":1}),
    );
    assert_eq!(hit, "alpha here\n");
    server.close_and_wait();
    let mut tiny = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "300")]);
    assert!(
        tiny.call_tool_err("search", args)
            .contains("raise output budget")
    );
    tiny.close_and_wait();
}

#[test]
fn test_search_budget_at_provisional_boundary() {
    let ws = TestWorkspace::new();
    let a = ws.write_text("a", "hit\nhit\n");
    let b = ws.write_text("b", &format!("hit\n{}\n", "x".repeat(300_000)));
    let args = json!({
        "paths": [a, b], "mode": "regex", "pattern": "hit",
        "locations_only": true, "respect_gitignore": false
    });
    let mut server = McpSession::spawn(&ws);
    let full = server.call_tool("search", args.clone());
    assert_eq!(full.field("shown"), "3");
    assert_eq!(full.field("delivery"), "complete");
    let two = server.call_tool("search", with(&args, json!({"max_results": 2})));
    let budget = two.raw.wire_len;
    assert!(budget < full.raw.wire_len);

    let mut exact =
        McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", &budget.to_string())]);
    let page = exact.call_tool_with_limit("search", args.clone(), budget);
    assert_eq!(page.raw.wire_len, budget);
    assert_eq!(page.body, two.body);
    assert_eq!(page.field("scope"), "incomplete");
    assert_eq!(page.field("observed_matches"), "3");
    assert_eq!(page.field("shown"), "2");
    assert_eq!(page.field("delivery"), "clipped");
    assert_eq!(page.field("omitted_line"), "1");
    assert_eq!(page.field("unchecked_root"), "2");
    assert_eq!(page.field("restart_line"), "2");
    assert!(!page.has("continuation"));
    exact.close_and_wait();

    let mut short = McpSession::spawn_with_env(
        &ws,
        &[("LARGEFILE_MAX_OUTPUT_BYTES", &(budget - 1).to_string())],
    );
    short.call_tool_invalid_params("search", args.clone());
    short.close_and_wait();

    ws.write_text("a", &"hit\n".repeat(60));
    let args = with(&args, json!({"max_results": 100}));
    let one = server.call_tool("search", with(&args, json!({"max_results": 1})));
    let budget = one.raw.wire_len;
    let mut limited =
        McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", &budget.to_string())]);
    let page = limited.call_tool_with_limit("search", args.clone(), budget);
    assert_eq!(page.field("shown"), "1");
    assert_eq!(page.field("omitted_line"), "1");
    let resume = with(&args, json!({"continuation": page.field("continuation")}));
    let next = server.call_tool("search", resume);
    assert_eq!(next.body.lines().nth(1), Some("2:1"));
    limited.close_and_wait();
    server.close_and_wait();
}

fn assert_provisional(page: &ToolReply, checked: &str, restart: usize) {
    assert_eq!(page.field("scope"), "incomplete");
    assert!(!page.has("total_matches"));
    assert_eq!(page.field("files_searched"), "0");
    assert_eq!(page.field("reason"), "regex_line_limit");
    assert_eq!(page.field("evidence"), "provisional");
    assert_eq!(page.field("checked_lines"), checked);
    assert_eq!(page.usize_field("restart_line"), restart);
}

fn set_modified(path: &Path, time: std::time::SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_eq!(path.metadata().unwrap().modified().unwrap(), time);
}

#[test]
fn test_search_scope_overlaps_and_discovery() {
    let ws = TestWorkspace::new();
    let [src, tests, readme] = ws.seed_search_inputs();
    let mut server = McpSession::spawn(&ws);
    let seeded = json!({
        "paths":[src, tests, readme, src.join("config.py"), tests], "pattern":PATTERN,
        "mode":"regex", "include_pattern":"*.py"
    });
    let counts = server.call_tool("search", with(&seeded, json!({"count_only":true})));
    assert_complete(&counts, 4);
    assert_eq!(counts.field("files_searched"), "4");
    assert_eq!(counts.field("total_matches"), "7");
    assert_eq!(counts.field("overlaps"), "3");
    assert_eq!(counts.field("owner"), "first_eligible_root");
    assert_eq!(
        counts.body,
        concat!(
            "[1] \"config.py\" matches=2\n",
            "[1] \"tools.py\" matches=2\n",
            "[2] \"unit/test_tools_find_files.py\" matches=1\n",
            "[2] \"unit/test_tools_search_directory.py\" matches=2"
        )
    );
    let locations = server.call_tool("search", with(&seeded, json!({"locations_only":true})));
    assert_complete(&locations, 7);
    assert_eq!(locations.field("overlaps"), "3");
    assert!(
        locations
            .body
            .starts_with("[1] \"config.py\"\n120:5\n121:10")
    );
    assert!(
        locations
            .body
            .contains("[2] \"unit/test_tools_search_directory.py\"\n321:")
    );
    assert!(!locations.body.contains("max_dir_search_files"));
    let found = server.call_tool(
        "find_files",
        json!({"absolute_dir_path":tests, "pattern":"*.py"}),
    );
    let mut names = parse_find_files_rel_paths(&tests, &found.body);
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "unit/test_tools_find_files.py",
            "unit/test_tools_search_directory.py"
        ]
    );

    let left = ws.path("left");
    let right = ws.path("right");
    ws.write_text(".gitignore", "*.log\n*.tmp\n");
    ws.write_text("left/.gitignore", "!keep.log\n");
    ws.write_text("left/.ignore", "keep.log\n!show.log\n");
    for base in [&left, &right] {
        ws.write_text(base.join("config.py"), "x x");
    }
    for name in [".hidden", "keep.log", "show.log", "x.tmp"] {
        ws.write_text(left.join(name), "x\n");
    }
    ws.write_text("left/sub/data.py", "other");
    ws.write_text("left/node_modules/x.py", "x");
    ws.write_text("unrelated", "x");

    let args = json!({"paths":[left, right, right.join("config.py"), left], "mode":"literal", "pattern":"x"});
    let result = server.call_tool("search", args.clone());
    assert_complete(&result, 3);
    assert_eq!(result.field("total_matches"), "3");
    assert!(result.usize_field("overlaps") > 0);
    assert_eq!(
        result.body,
        "[1] \"config.py\"\n1:1 x x\n[1] \"show.log\"\n1:1 x\n[2] \"config.py\"\n1:1 x x"
    );
    let filtered = server.call_tool("search", with(&args, json!({"include_pattern":"*.py"})));
    assert_eq!(filtered.field("total_matches"), "2");
    assert_eq!(
        filtered.body,
        "[1] \"config.py\"\n1:1 x x\n[2] \"config.py\"\n1:1 x x"
    );
    let all = server.call_tool(
        "search",
        with(
            &args,
            json!({"include_hidden":true, "respect_gitignore":false}),
        ),
    );
    assert!(all.body.contains(".hidden") && all.body.contains("keep.log"));
    assert!(!all.body.contains("node_modules") && !all.body.contains("unrelated"));

    let listing = server.call_tool(
        "list_directory",
        json!({"absolute_dir_path":left, "max_depth":2}),
    );
    let entries = parse_list_directory_entries(&listing.body);
    assert_eq!(entries[0], ("sub".into(), "dir".into(), Some(1)));
    assert_eq!(entries[1], ("sub/data.py".into(), "file".into(), Some(5)));
    assert_eq!(entries[2].0, "config.py");
    let top = server.call_tool(
        "list_directory",
        json!({"absolute_dir_path":left, "max_entries":1}),
    );
    assert_eq!(parse_list_directory_names(&top.body), ["sub"]);
    let files = server.call_tool(
        "find_files",
        json!({"absolute_dir_path":left, "pattern":"*.py", "max_depth":1}),
    );
    assert_eq!(
        parse_find_files_rel_paths(&left, &files.body),
        ["config.py"]
    );
    let typo = json!({"absolute_dir_path":left, "pattern":"confg.py"});
    let exact = server.call_tool("find_files", typo.clone());
    assert_complete(&exact, 0);
    assert!(parse_find_files_rel_paths(&left, &exact.body).is_empty());
    let fuzzy = server.call_tool("find_files", with(&typo, json!({"fuzzy":true})));
    assert_eq!(
        parse_find_files_rel_paths(&left, &fuzzy.body),
        ["config.py"]
    );

    let binary_only = ws.path("binary_only");
    ws.write_bytes(
        "binary_only/payload.png",
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRneedle\n",
    );
    ws.write_text("binary_only/text.txt", "needle\n");
    let binary_control = server.call_tool(
        "search",
        json!({"paths":[binary_only], "mode":"literal", "pattern":"needle"}),
    );
    assert_complete(&binary_control, 1);
    assert_eq!(binary_control.field("files_searched"), "1");
    assert_eq!(binary_control.field("total_matches"), "1");
    assert_eq!(binary_control.field("binary"), "1");
    assert!(!binary_control.has("issue"));
    assert_eq!(binary_control.body, "[1] \"text.txt\"\n1:1 needle");

    ws.write_bytes("right/image.png", b"GIF89a");
    let mixed = server.call_tool(
        "search",
        with(
            &args,
            json!({"paths":[right, ws.path("gone"), left.join("keep.log")]}),
        ),
    );
    for key in ["absent", "excluded", "binary", "files_searched"] {
        assert_eq!(mixed.field(key), "1", "{key}");
    }
    assert_eq!(mixed.field("scope"), "incomplete");
    assert_eq!(mixed.body, "[1] \"config.py\"\n1:1 x x");
    server.close_and_wait();
}

fn assert_file_matches(
    server: &mut McpSession,
    root: &Path,
    glob: &str,
    options: &Value,
    expected: &[&str],
) {
    let found = server.call_tool(
        "find_files",
        with(options, json!({"absolute_dir_path":root, "pattern":glob})),
    );
    let matches = server.call_tool(
        "search",
        with(
            options,
            json!({
                "paths":[root], "pattern":"hit", "mode":"literal", "include_pattern":glob
            }),
        ),
    );
    for reply in [&found, &matches] {
        assert_complete(reply, expected.len());
        assert_eq!(reply.usize_field("total_matches"), expected.len(), "{glob}");
    }
    let mut files = parse_find_files_rel_paths(root, &found.body);
    files.sort_unstable();
    assert_eq!(files, expected, "find_files {glob} in {}", root.display());
    assert_eq!(
        matches.usize_field("files_searched"),
        expected.len(),
        "{glob}"
    );
    let mut groups = Vec::new();
    let mut lines = matches.body.lines();
    while let Some(group) = lines.next() {
        groups.push(group);
        assert_eq!(lines.next(), Some("1:1 hit"), "{glob} {group}");
    }
    groups.sort_unstable();
    let expected_groups: Vec<_> = expected
        .iter()
        .map(|name| format!("[1] {name:?}"))
        .collect();
    assert_eq!(
        groups,
        expected_groups,
        "search {glob} in {}",
        root.display()
    );
}

fn assert_visible(server: &mut McpSession, root: &Path, options: Value, expected: &[&str]) {
    let listing = server.call_tool(
        "list_directory",
        with(&options, json!({"absolute_dir_path":root, "max_depth":2})),
    );
    assert_complete(&listing, expected.len());
    let mut names = parse_list_directory_names(&listing.body);
    names.sort_unstable();
    assert_eq!(names, expected, "list_directory in {}", root.display());
    assert_file_matches(server, root, "*", &options, expected);
}

#[test]
fn test_ignore_rules_unicode_large_mixed_braces_and_bom() {
    let ws = TestWorkspace::new();
    let mut server = McpSession::spawn(&ws);
    let respect = json!({"respect_gitignore":true});
    for inherited in [false, true] {
        let base = ws.path(format!("unicode-{inherited}"));
        let root = base.join("project");
        let (rules, anchor) = if inherited {
            (&base, "/project/")
        } else {
            (&root, "")
        };
        ws.write_text(
            rules.join(".gitignore"),
            &format!("{anchor}?.txt\n!ø.txt\n[é].log\n\\#?.log\n?.cache/"),
        );
        for name in [
            "é.txt",
            "a.txt",
            "bc.txt",
            "ø.txt",
            "é.log",
            "#文.log",
            "z.cache",
            "文.cache/nested",
        ] {
            ws.write_text(root.join(name), "hit\n");
        }
        assert_visible(
            &mut server,
            &root,
            respect.clone(),
            &["bc.txt", "z.cache", "ø.txt"],
        );

        let base = ws.path(format!("large-{inherited}"));
        let root = base.join("project");
        let mut rules = String::new();
        let suffix = "r".repeat(96);
        let count = if inherited { 8000 } else { 4000 };
        for i in 0..count {
            writeln!(rules, "/{i:04}{suffix}").unwrap();
        }
        rules.push_str("?.txt\n");
        assert_eq!(rules.len(), if inherited { 816_006 } else { 408_006 });
        for name in ["one.txt", "a.txt", "z.log", "book.rs"] {
            ws.write_text(root.join(name), "hit\n");
        }
        let expected: &[&str] = if inherited {
            rules.push_str("!a.txt\n/one.txt\n/b?ok.rs\nz.log\n?.cache/\n/project/?.obj\n");
            let s = "s".repeat(95);
            let t = "t".repeat(94);
            for i in 0..512 {
                writeln!(rules, "/{i:04}{s}?\n/{i:04}{t}*x").unwrap();
            }
            rules.push_str("![z].log\n![b].txt\n");
            ws.write_text(root.join(".ignore"), "!x.obj\n");
            for name in [
                "b.txt",
                "é.txt",
                "q.cache",
                "x.obj",
                "y.obj",
                "文.cache/pruned",
            ] {
                ws.write_text(root.join(name), "hit\n");
            }
            &[
                "a.txt", "b.txt", "book.rs", "one.txt", "q.cache", "x.obj", "z.log",
            ]
        } else {
            &["book.rs", "one.txt", "z.log"]
        };
        let dir = if inherited { &base } else { &root };
        ws.write_text(dir.join(".gitignore"), &rules);
        assert_visible(&mut server, &root, respect.clone(), expected);
    }

    let braces = ws.path("braces");
    for name in ["file1.txt", "file2.txt", "file{1,2}.txt"] {
        ws.write_text(braces.join(name), "hit\n");
    }
    for rules in ["file{1,2}.txt\n", "file{1,2}.txt\n?.log\n"] {
        ws.write_text(braces.join(".gitignore"), rules);
        assert_visible(&mut server, &braces, json!({}), &["file1.txt", "file2.txt"]);
    }

    let bom = ws.path("bom");
    ws.write_text(bom.join(".gitignore"), "\u{feff}secret.log\nkeep.txt\n");
    let names = ["keep.txt", "secret.log", "visible.txt"];
    for name in names {
        ws.write_text(bom.join(name), "hit\n");
    }
    assert_visible(&mut server, &bom, json!({}), &["visible.txt"]);
    assert_visible(
        &mut server,
        &bom,
        json!({"respect_gitignore":false}),
        &names,
    );
    server.close_and_wait();
    let mut override_env =
        McpSession::spawn_with_env(&ws, &[("LARGEFILE_RESPECT_GITIGNORE", "false")]);
    assert_visible(&mut override_env, &bom, json!({}), &names);
    assert_visible(&mut override_env, &bom, respect, &["visible.txt"]);
    override_env.close_and_wait();
}

#[test]
fn test_filename_punctuation_glob_table_and_hidden_parent() {
    let ws = TestWorkspace::new();
    let root = ws.path("punctuation");
    for name in [
        "v{1,2}.txt",
        "v{q}.txt",
        "vq.txt",
        "v1.txt",
        "v2.txt",
        "v[.txt",
        "v}.txt",
        "v^.txt",
        "vé.txt",
        "va.txt",
        "vM.TXT",
        "vz.txt",
        "v_.txt",
        "vØ.txt",
        "vſ.txt",
        "vİ.txt",
    ] {
        ws.write_text(root.join(name), "hit\n");
    }
    let windows = cfg!(windows);
    let letters = &["vM.TXT", "va.txt", "vq.txt", "vz.txt"];
    let cases: &[(&str, &[&str])] = &[
        ("v{1,2}.txt", &["v{1,2}.txt"]),
        ("v{q}.txt", &["v{q}.txt"]),
        ("v[.txt", &["v[.txt"]),
        ("v[[]*.txt", &["v[.txt"]),
        ("v[{}].txt", &["v}.txt"]),
        ("v[^1].txt", &["v1.txt", "v^.txt"]),
        (
            "v[!1-2].txt",
            if windows {
                &[
                    "vM.TXT", "v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt", "v}.txt",
                    "vØ.txt", "vé.txt", "vİ.txt", "vſ.txt",
                ]
            } else {
                &[
                    "v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt", "v}.txt", "vØ.txt",
                    "vé.txt", "vİ.txt", "vſ.txt",
                ]
            },
        ),
        ("V[É].txt", if windows { &["vé.txt"] } else { &[] }),
        ("v[a-Z].txt", if windows { letters } else { &[] }),
        (
            "v[!a-Z].txt",
            if windows {
                &[
                    "v1.txt", "v2.txt", "v[.txt", "v^.txt", "v_.txt", "v}.txt", "vØ.txt", "vé.txt",
                    "vİ.txt", "vſ.txt",
                ]
            } else {
                &[
                    "v1.txt", "v2.txt", "v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt",
                    "v}.txt", "vØ.txt", "vé.txt", "vİ.txt", "vſ.txt",
                ]
            },
        ),
        (
            "v[0-9a-Z].txt",
            if windows {
                &["v1.txt", "v2.txt", "vM.TXT", "va.txt", "vq.txt", "vz.txt"]
            } else {
                &["v1.txt", "v2.txt"]
            },
        ),
        (
            "v[A-z].txt",
            if windows {
                letters
            } else {
                &["v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt"]
            },
        ),
        (
            "v[0-A].txt",
            if windows {
                &["v1.txt", "v2.txt", "v[.txt", "v^.txt", "v_.txt", "va.txt"]
            } else {
                &["v1.txt", "v2.txt"]
            },
        ),
        ("v[z-a].txt", &[]),
        (
            "v[!z-a].txt",
            if windows {
                &[
                    "v1.txt", "v2.txt", "vM.TXT", "v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt",
                    "vz.txt", "v}.txt", "vØ.txt", "vé.txt", "vİ.txt", "vſ.txt",
                ]
            } else {
                &[
                    "v1.txt", "v2.txt", "v[.txt", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt",
                    "v}.txt", "vØ.txt", "vé.txt", "vİ.txt", "vſ.txt",
                ]
            },
        ),
        (
            "v[/-Z].txt",
            if windows {
                &["vM.TXT", "v^.txt", "v_.txt", "va.txt", "vq.txt", "vz.txt"]
            } else {
                &["v1.txt", "v2.txt"]
            },
        ),
        ("v[ø].txt", if windows { &["vØ.txt"] } else { &[] }),
        ("v[İ].txt", &["vİ.txt"]),
    ];
    let mut server = McpSession::spawn(&ws);
    let defaults = json!({});
    for &(pattern, expected) in cases {
        assert_file_matches(&mut server, &root, pattern, &defaults, expected);
    }

    let root = ws.path("characters");
    for name in ["é.txt", "a.txt", "éa.txt"] {
        ws.write_text(root.join(name), "hit");
    }
    for (pattern, expected) in [
        ("?.txt", &["a.txt", "é.txt"][..]),
        ("??.txt", &["éa.txt"][..]),
        ("[éa].txt", &["a.txt", "é.txt"][..]),
        ("é?.txt", &["éa.txt"][..]),
    ] {
        assert_file_matches(&mut server, &root, pattern, &defaults, expected);
    }

    let root = ws.path(".worktrees/repo");
    ws.write_text(".worktrees/.ignore", "ignored.txt\n");
    for name in ["visible.txt", ".hidden.txt", "ignored.txt"] {
        ws.write_text(root.join(name), "hit");
    }
    assert_visible(
        &mut server,
        &root,
        json!({"respect_gitignore":true}),
        &["visible.txt"],
    );
    assert_visible(
        &mut server,
        &root,
        json!({"respect_gitignore":false}),
        &["ignored.txt", "visible.txt"],
    );
    server.close_and_wait();
}

#[test]
fn test_directory_caps_pagination_fuzzy_and_compact_budget_fallbacks() {
    let ws = TestWorkspace::new();
    check_listing_limits(&ws);
    check_discovery_order_and_resume(&ws);
    check_small_pages(&ws);
    check_directory_snippet_pages(&ws);
}

fn check_listing_limits(ws: &TestWorkspace) {
    let root = ws.path("limit");
    for i in 0..256 {
        ws.write_bytes(root.join(format!("a/child{i}")), b"");
    }
    fs::create_dir(root.join("a/subdir")).unwrap();
    ws.write_text(root.join("a/.hidden"), "");
    ws.write_text(root.join("a/.ignore"), "child0\n");
    ws.write_bytes(root.join("b/.ignore"), &vec![b'x'; 1024 * 1024 + 1]);
    let mut server = McpSession::spawn(ws);
    let partial = server.call_tool(
        "list_directory",
        json!({"absolute_dir_path":root, "max_entries":1}),
    );
    assert_eq!(partial.field("scope"), "incomplete");
    assert_eq!(partial.field("reason"), "entry_limit");
    assert_eq!(partial.field("unchecked"), "\"b\"");
    assert_eq!(partial.body, "\"a\" type=dir child_count=256");

    let root = ws.path("filtered");
    ws.write_text(root.join(".gitignore"), "*.ignored\n");
    for name in [
        "a.txt",
        "b.txt",
        "z.ignored",
        "sub/visible.txt",
        "sub/skip.ignored",
        "sub/.hidden",
        "sub/__pycache__/secret",
        ".git/secret",
    ] {
        ws.write_text(root.join(name), "x");
    }
    let exact = server.call_tool(
        "list_directory",
        json!({"absolute_dir_path":root, "max_depth":1, "max_entries":3}),
    );
    assert_complete(&exact, 3);
    assert!(!exact.has("unchecked") && !exact.has("reason"));
    assert_eq!(
        parse_list_directory_entries(&exact.body),
        [
            ("sub".into(), "dir".into(), Some(1)),
            ("a.txt".into(), "file".into(), Some(1)),
            ("b.txt".into(), "file".into(), Some(1)),
        ]
    );

    let root = ws.path("static");
    for name in [
        "alpha/__pycache__",
        "alpha/regular.txt",
        "alpha/node_modules/ignored",
        "beta/visible.txt",
        "__pycache__/cache",
        ".git/internal",
    ] {
        ws.write_text(root.join(name), "hit");
    }
    let options = json!({"include_hidden":true, "respect_gitignore":false});
    let list = with(&options, json!({"absolute_dir_path":root, "max_depth":2}));
    let nested = server.call_tool("list_directory", list.clone());
    assert_complete(&nested, 5);
    let entries = parse_list_directory_entries(&nested.body);
    assert_eq!(entries[0], ("alpha".into(), "dir".into(), Some(2)));
    assert_eq!(
        entries[1],
        ("alpha/__pycache__".into(), "file".into(), Some(3))
    );
    assert_eq!(
        parse_list_directory_names(&nested.body),
        [
            "alpha",
            "alpha/__pycache__",
            "alpha/regular.txt",
            "beta",
            "beta/visible.txt"
        ]
    );
    assert_file_matches(
        &mut server,
        &root,
        "*",
        &options,
        &["alpha/__pycache__", "alpha/regular.txt", "beta/visible.txt"],
    );
    let stop = server.call_tool("list_directory", with(&list, json!({"max_entries":2})));
    assert_eq!(stop.field("scope"), "incomplete");
    assert_eq!(stop.field("reason"), "entry_limit");
    assert_eq!(stop.json_str("unchecked"), "alpha/regular.txt");
    assert_eq!(
        parse_list_directory_names(&stop.body),
        ["alpha", "alpha/__pycache__"]
    );
    server.close_and_wait();

    let mut cleared = McpSession::spawn_with_env(ws, &[("LARGEFILE_IGNORED_DIR_PATTERNS", "")]);
    assert_file_matches(
        &mut cleared,
        &root,
        "*",
        &options,
        &[
            ".git/internal",
            "__pycache__/cache",
            "alpha/__pycache__",
            "alpha/node_modules/ignored",
            "alpha/regular.txt",
            "beta/visible.txt",
        ],
    );
    cleared.close_and_wait();
}

fn check_discovery_order_and_resume(ws: &TestWorkspace) {
    let root = ws.path("ranked");
    let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    for (name, seconds) in [("abcde", 0), ("abcdf", 1), ("abczz", 2)] {
        let file = ws.write_text(root.join(name), "");
        set_modified(&file, time + Duration::from_secs(seconds));
    }
    let fuzzy = json!({"absolute_dir_path":root, "pattern":"abcde", "fuzzy":true});
    let mut server = McpSession::spawn(ws);
    let ranked = server.call_tool("find_files", fuzzy.clone());
    assert_eq!(ranked.field("order"), "newest_first");
    assert_eq!(
        parse_find_files_rel_paths(&root, &ranked.body),
        ["abcdf", "abcde"]
    );
    let ties = ws.path("ties");
    for name in ["c.py", "a.py", "b.py", "other.txt"] {
        let file = ws.write_text(ties.join(name), "hit");
        set_modified(&file, time);
    }
    let glob = json!({"absolute_dir_path":ties, "pattern":"*.py", "fuzzy":true});
    let tied = server.call_tool("find_files", glob.clone());
    assert_complete(&tied, 3);
    assert_eq!(
        parse_find_files_rel_paths(&ties, &tied.body),
        ["a.py", "b.py", "c.py"]
    );
    let clipped = server.call_tool("find_files", with(&glob, json!({"max_results":2})));
    assert_eq!(clipped.field("delivery"), "clipped");
    assert_eq!(clipped.field("total_matches"), "3");
    assert_eq!(
        parse_find_files_rel_paths(&ties, &clipped.body),
        ["a.py", "b.py"]
    );
    server.close_and_wait();

    let mut strict = McpSession::spawn_with_env(ws, &[("LARGEFILE_FUZZY_THRESHOLD", "0.9")]);
    let exact = strict.call_tool("find_files", fuzzy.clone());
    assert_eq!(parse_find_files_rel_paths(&root, &exact.body), ["abcde"]);
    strict.close_and_wait();

    let mut capped = McpSession::spawn_with_env(ws, &[("LARGEFILE_MAX_DIR_SEARCH_FILES", "1")]);
    let partial = capped.call_tool("find_files", fuzzy);
    assert_eq!(partial.field("scope"), "incomplete");
    assert_eq!(partial.field("order"), "traversal");
    assert_eq!(partial.field("observed_matches"), "1");
    assert!(!partial.has("total_matches"));
    assert_eq!(parse_find_files_rel_paths(&root, &partial.body), ["abcde"]);

    let root = ws.path("eligibility");
    ws.write_text(root.join("a.txt"), "seen");
    ws.write_text(root.join("b.txt"), "unseen");
    ws.write_text(root.join("c.txt"), "unseen");
    let mut args =
        json!({"paths":[root], "pattern":"seen", "mode":"literal", "include_pattern":"*.txt"});
    let first = capped.call_tool("search", args.clone());
    assert_eq!(first.field("scope"), "incomplete");
    assert_eq!(first.field("reason"), "file_limit");
    assert_eq!(first.json_str("unchecked"), "b.txt");
    assert_eq!(first.body, "[1] \"a.txt\"\n1:1 seen");
    args["continuation"] = json!(first.field("continuation"));
    capped.call_tool_invalid_params("search", with(&args, json!({"include_pattern":"b*"})));
    capped.call_tool_invalid_params("search", with(&args, json!({"paths":[root.join("b.txt")]})));
    ws.write_text(root.join(".ignore"), "b.txt\n");
    capped.call_tool_invalid_params("search", args);
    capped.close_and_wait();
}

fn check_small_pages(ws: &TestWorkspace) {
    let root = ws.path("counts");
    let mut expected = Vec::new();
    for i in 0..40 {
        let name = format!("text{i:02}.txt");
        ws.write_text(root.join(&name), "x\nx\n");
        expected.push(format!("[1] {name:?} matches=2"));
    }
    let mut server = McpSession::spawn_with_env(
        ws,
        &[
            ("LARGEFILE_MAX_OUTPUT_BYTES", "750"),
            ("LARGEFILE_TRUNCATE_LENGTH", "2000"),
        ],
    );
    let list =
        server.call_tool_with_limit("list_directory", json!({"absolute_dir_path":root}), 750);
    let find = server.call_tool_with_limit(
        "find_files",
        json!({"absolute_dir_path":root, "pattern":"*"}),
        750,
    );
    for (page, names) in [
        (&list, parse_list_directory_names(&list.body)),
        (&find, parse_find_files_rel_paths(&root, &find.body)),
    ] {
        assert_eq!(page.field("scope"), "complete");
        assert_eq!(page.field("delivery"), "clipped");
        assert_eq!(page.field("retry"), "narrow_directory");
        assert!((1..40).contains(&names.len()));
        assert_eq!(names.len(), page.usize_field("shown"));
    }
    assert_eq!(find.field("total_matches"), "40");

    let mut args = json!({"paths":[root], "mode":"literal", "pattern":"x", "count_only":true});
    let mut counts = Vec::new();
    loop {
        let page = server.call_tool_with_limit("search", args.clone(), 750);
        let shown = page.usize_field("shown");
        assert!(shown > 0);
        assert_eq!(page.body.lines().count(), shown);
        if counts.is_empty() {
            assert_eq!(page.field("total_matches"), "80");
            assert!(page.has("continuation"));
        }
        counts.extend(page.body.lines().map(str::to_owned));
        assert!(counts.len() <= expected.len());
        let Some(token) = page.get("continuation") else {
            assert_eq!(page.field("delivery"), "complete");
            break;
        };
        assert_eq!(page.field("delivery"), "clipped");
        args["continuation"] = json!(token);
    }
    assert_eq!(counts, expected);

    let log = ws.write_text("wide.txt", &format!("hit {}\nhit next\n", "x".repeat(2000)));
    for (tool, base) in [
        ("search", json!({"paths":[log], "mode":"literal"})),
        ("search_content", json!({"absolute_file_path":log})),
    ] {
        let mut args = with(&base, json!({"pattern":"hit", "context_lines":0}));
        let first = server.call_tool_with_limit(tool, args.clone(), 750);
        assert_eq!(first.field("total_matches"), "2");
        assert_eq!(first.field("shown"), "1");
        assert_eq!(first.field("snippets"), "omitted");
        assert_eq!(first.field("follow_up"), "read_content");
        assert_eq!(first.field("delivery"), "clipped");
        assert_eq!(first.body, "[1] \"wide.txt\"\n1:1");
        args["continuation"] = json!(first.field("continuation"));
        let next = server.call_tool_with_limit(tool, args, 750);
        assert_eq!(next.field("scope"), "suffix");
        assert_eq!(next.field("shown"), "1");
        assert_eq!(next.field("delivery"), "complete");
        assert!(!next.has("continuation"));
        assert_eq!(next.body, "[1] \"wide.txt\"\n2:1 hit next");
    }
    server.close_and_wait();
}

fn check_directory_snippet_pages(ws: &TestWorkspace) {
    let root = ws.path("python");
    let mut expected = Vec::new();
    let padding = "é".repeat(160);
    for file in 0..5 {
        let name = format!("src/m{file}.py");
        let mut text = String::new();
        for line in 1..=9 {
            let snippet = format!("def f_{file}_{line}(): pass # {padding}");
            writeln!(text, "{snippet}").unwrap();
            expected.push((format!("[1] {name:?}"), format!("{line}:1 {snippet}")));
        }
        ws.write_text(root.join(name), &text);
    }
    ws.write_text(root.join("src/skip.txt"), "def ignored(): pass\n");
    let mut server = McpSession::spawn_with_env(ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "8000")]);
    let mut args = json!({
        "paths":[root], "mode":"literal", "pattern":"def ", "include_pattern":"*.py", "max_results":100
    });
    let mut delivered = 0;
    loop {
        let page = server.call_tool_with_limit("search", args.clone(), DEFAULT_WIRE_LIMIT);
        if delivered == 0 {
            assert_eq!(page.field("scope"), "complete");
            assert_eq!(page.usize_field("total_matches"), expected.len());
            assert_eq!(page.field("files_searched"), "5");
            assert!(page.has("continuation"));
        } else {
            assert_eq!(page.field("scope"), "suffix");
            assert_eq!(
                page.usize_field("observed_matches"),
                expected.len() - delivered
            );
        }
        let start = delivered;
        let mut group = "";
        for row in page.body.lines() {
            if row.starts_with("[1] ") {
                group = row;
            } else {
                let (file, snippet) = &expected[delivered];
                assert_eq!(group, file);
                assert_eq!(row, snippet);
                delivered += 1;
            }
        }
        assert!(delivered > start);
        assert_eq!(delivered - start, page.usize_field("shown"));
        let Some(token) = page.get("continuation") else {
            assert_eq!(page.field("delivery"), "complete");
            break;
        };
        assert_eq!(page.field("delivery"), "clipped");
        assert!(delivered < expected.len());
        args["continuation"] = json!(token);
    }
    assert_eq!(delivered, expected.len());
    server.close_and_wait();
}
