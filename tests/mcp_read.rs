mod common;

use std::{collections::BTreeMap, fs, io::Write, path::Path};

use common::{
    McpSession, TestWorkspace, encode_utf7_with_bom, encode_utf8_with_bom, encode_utf16be,
    encode_utf16le, encode_utf32be, encode_utf32le, sha256_hex,
};
use serde_json::{Value, json};

fn assert_window(status: &BTreeMap<String, String>, observed_end: usize) {
    assert_eq!(status["scope"], "window");
    assert_eq!(status["observed_end"], observed_end.to_string());
    assert_eq!(status["validation"], "local-only");
    for key in ["content_hash", "total_lines", "start_line", "end_line"] {
        assert!(!status.contains_key(key), "unexpected {key} in {status:?}");
    }
}

fn resume(args: &mut Value, status: &BTreeMap<String, String>, received: usize) -> bool {
    if let Some(token) = status.get("continuation") {
        assert_eq!(status["slice"], "incomplete");
        assert_eq!(status["next_byte"], received.to_string());
        assert_ne!(args["continuation"], token.as_str());
        args["continuation"] = json!(token);
        true
    } else {
        assert_eq!(status["slice"], "complete");
        assert_eq!(status["delivery"], "complete");
        assert!(!status.contains_key("next_byte"));
        false
    }
}

fn assert_tool_error(session: &mut McpSession, path: &Path, mut args: Value, reason: &str) {
    args["absolute_file_path"] = json!(path);
    let frame = session.call_tool_raw("read_content", args);
    let result = &frame.json["result"];
    assert_eq!(result["isError"], true, "{}", frame.json);
    let message = result["content"][0]["text"].as_str().unwrap();
    assert!(
        message.contains(reason),
        "expected {reason:?} in {message:?}"
    );
}

#[test]
fn ambiguous_nuls_require_a_declaration_to_establish_absence() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let bytes: Vec<_> = "日本語αβ\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let path = ws.write_bytes("wide.txt", &bytes);
    let mut args = json!({"paths":[path],"mode":"literal","pattern":"日本語"});
    let auto = session.call_tool("search", args.clone());
    assert_eq!(auto.field("scope"), "incomplete");
    assert_eq!(auto.field("issue"), "ambiguous_nul");
    assert_eq!(auto.field("skipped"), "1");
    assert!(!auto.has("total_matches"));
    args["encoding"] = json!("utf-16le");
    let hit = session.call_tool("search", args);
    assert_eq!(hit.field("total_matches"), "1");
    assert!(hit.body.contains("1:1 日本語"));
    session.close_and_wait();
}

#[test]
fn declared_decoding_and_search_coverage() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let bytes = b"\x93\xfa\x96\x7b\x8c\xea\n";
    let path = ws.write_bytes("short.txt", bytes);
    let args = json!({"paths":[path],"mode":"literal","pattern":"日本語"});
    let auto = session.call_tool("search", args.clone());
    assert_eq!(auto.field("scope"), "incomplete");
    assert_eq!(auto.field("encoding_warning"), "inferred-read-only");
    assert_eq!(auto.field("issue"), "inferred_encoding");
    assert_eq!(auto.field("observed_matches"), "0");
    assert!(!auto.has("total_matches"));
    for mode in ["lines", "semantic"] {
        let err = session.read_error(&path, json!({"pattern":"日本語","mode":mode}));
        assert!(
            err.contains("scope=incomplete") && err.contains("windows-1252"),
            "{err}"
        );
    }
    let mut declared = args;
    declared["encoding"] = json!("shift_jis");
    let hit = session.call_tool("search", declared.clone());
    assert_eq!(hit.field("total_matches"), "1");
    assert!(hit.body.contains("1:1 日本語"));
    for paths in [json!([ws.root()]), json!([path, path])] {
        declared["paths"] = paths;
        session.call_tool_invalid_params("search", declared.clone());
    }
    let err = session.call_tool_err("edit_content",json!({"absolute_file_path":path,"preview":true,"changes":[{"search":"日本語","replace":"text"}]}));
    assert!(
        err.contains("committed=false") && err.contains("Invalid or incomplete encoded text"),
        "{err}"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);

    for (raw, encoding, expected) in [
        (bytes.as_slice(), "shift_jis", "日本語\n"),
        (bytes, "windows-1252", "“ú–{Œê\n"),
        (b"\x81\x60", "shift_jis", "\u{ff5e}"),
        (b"\x81\x60", "cp932", "\u{ff5e}"),
        (b"\x87\x40", "shift_jis", "\u{2460}"),
        (b"\x87\x40", "cp932", "\u{2460}"),
        (b"\x80", "windows-1252", "€"),
        (b"\x81", "windows-1252", "\u{81}"),
        (b"\x80", "gbk", "€"),
        (b"\xef\xbb\xbf", "utf8", ""),
        (b"\xef\xbb\xbf\xef\xbb\xbf", "utf8", "\u{feff}"),
    ] {
        fs::write(&path, raw).unwrap();
        let (status, text) = session.read_content(&path, json!({"encoding":encoding}));
        assert_eq!(text, expected);
        assert_eq!(status["encoding_source"], "declared");
        assert_eq!(status["content_hash"], sha256_hex(raw));
        assert_eq!(
            status["total_lines"],
            expected.split_inclusive('\n').count().to_string()
        );
    }
    for raw in [b"\x81".as_slice(), b"\xef\xbb\xbftext", b"GIF89aXYZ"] {
        fs::write(&path, raw).unwrap();
        for (tool, args) in [
            (
                "read_content",
                json!({"absolute_file_path":path,"encoding":"shift_jis"}),
            ),
            (
                "get_overview",
                json!({"absolute_file_path":path,"encoding":"shift_jis"}),
            ),
            (
                "search",
                json!({"paths":[path],"mode":"literal","pattern":"text","encoding":"shift_jis"}),
            ),
        ] {
            session.call_tool_err(tool, args);
        }
    }
    session.close_and_wait();
}

#[test]
fn lone_cr_across_blocks_and_declared_pages() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "1100")]);
    let raw = format!("{}\r日\r\r\nb\rc\r", "a".repeat(32767));
    let path = ws.write_text("paged.txt", &raw);
    let mut args = json!({"encoding":"utf8"});
    let mut all = String::new();
    loop {
        let (status, body) = session.read_content(&path, args.clone());
        assert_eq!(status["total_lines"], "2");
        all.push_str(&body);
        let first = args.get("continuation").is_none();
        if !resume(&mut args, &status, all.len()) {
            break;
        }
        if first {
            session.read_error(&path, json!({"continuation":args["continuation"]}));
            session.read_error(
                &path,
                json!({"continuation":args["continuation"],"encoding":"utf8","mode":"tail"}),
            );
        }
    }
    assert_eq!(all, raw.replace("\r\n", "\n"));
    for fast in [false, true] {
        assert_eq!(
            session
                .read_content(&path, json!({"mode":"tail","limit":1,"fast":fast}))
                .1,
            "b\rc\r"
        );
    }
    let mut search = json!({"paths":[path],"mode":"literal","pattern":"\r","encoding":"utf8","max_results":1,"locations_only":true});
    let hit = session.call_tool("search", search.clone());
    assert!(hit.body.ends_with("1:32768"));
    search["continuation"] = json!(hit.field("continuation"));
    let next = session.call_tool("search", search.clone());
    assert!(next.body.ends_with("2:2"));
    search.as_object_mut().unwrap().remove("encoding");
    session.call_tool_invalid_params("search", search);
    session.close_and_wait();
}

#[test]
fn test_decoded_reads_and_late_codec_retries() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let path = ws.path("  café 文.log");
    let text = "hello你好🌍\r\nbye\rend";
    let sample = "This is a longer text file without BOM. ".repeat(10)
        + &"\nMultiple lines help detection.\n".repeat(5);
    let sample = sample.as_str();
    for (raw, decoded, encoding, inferred) in [
        (text.as_bytes().to_vec(), text, "UTF-8", false),
        (encode_utf8_with_bom(text), text, "UTF-8", false),
        (encode_utf16le(text, true), text, "UTF-16LE", false),
        (encode_utf16be(text, true), text, "UTF-16BE", false),
        (encode_utf16le(sample, false), sample, "UTF-16LE", true),
        (encode_utf16be(sample, false), sample, "UTF-16BE", true),
        (encode_utf32le(text, true), text, "UTF-32LE", false),
        (encode_utf32be(text, true), text, "UTF-32BE", false),
        (encode_utf7_with_bom("你好\n"), "你好\n", "UTF-7", false),
        (b"plain +- ASCII".to_vec(), "plain +- ASCII", "UTF-8", false),
        (
            b"BM is a string\nMZ".to_vec(),
            "BM is a string\nMZ",
            "UTF-8",
            false,
        ),
        (
            b"\x93caf\xe9\x94 \x80".to_vec(),
            "“café” €",
            "windows-1252",
            true,
        ),
        (b"caf\xe9".to_vec(), "café", "windows-1252", true),
        (vec![], "", "UTF-8", false),
    ] {
        fs::write(&path, &raw).unwrap();
        let hash = sha256_hex(&raw);
        let normalized = decoded.replace("\r\n", "\n");
        let lines: Vec<_> = normalized.split_inclusive('\n').collect();
        for (mode, limit, expected) in [
            ("lines", 100, normalized.as_str()),
            ("head", 1, lines.first().copied().unwrap_or_default()),
            ("tail", 1, lines.last().copied().unwrap_or_default()),
        ] {
            for fast in [false, true] {
                if fast && mode == "lines" {
                    continue;
                }
                let args = json!({"mode": mode, "limit": limit, "fast": fast});
                let (status, content) = session.read_content(&path, args);
                assert_eq!(content, expected, "{encoding} {mode} fast={fast}");
                assert_eq!(status["encoding"], encoding);
                assert_eq!(
                    status.get("encoding_warning").map(String::as_str),
                    inferred.then_some("inferred-read-only")
                );
                if fast {
                    assert_window(&status, raw.len());
                } else {
                    assert_eq!(status["scope"], "complete");
                    assert_eq!(status["content_hash"], hash);
                    assert_eq!(status["total_lines"], lines.len().to_string());
                }
            }
        }
    }

    let mut raw = b"first\n".to_vec();
    raw.resize(raw.len() + 150_000, b'x');
    raw.extend_from_slice(b"\n\x80");
    fs::write(&path, &raw).unwrap();
    for (args, expected) in [
        (json!({"offset": 3}), "€"),
        (json!({"mode": "head", "limit": 1}), "first\n"),
        (json!({"mode": "tail", "limit": 1}), "€"),
    ] {
        let (status, content) = session.read_content(&path, args);
        assert_eq!(content, expected);
        assert_eq!(status["total_lines"], "3");
        assert_eq!(status["encoding"], "windows-1252");
        assert_eq!(status["encoding_warning"], "inferred-read-only");
        assert_eq!(status["content_hash"], sha256_hex(&raw));
    }

    for bytes in [
        b"+/v8-+A".as_slice(),
        b"+/v8-+2AA-",
        b"\xef\xbb\xbf\xf0\x9f",
        b"\xff\xfeX",
        b"\0\0\xfe\xffX",
    ] {
        fs::write(&path, bytes).unwrap();
        assert_tool_error(&mut session, &path, json!({}), "Invalid or incomplete");
    }
    session.close_and_wait();
}

#[test]
fn test_read_continuation_and_rotation() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let path = ws.path("active.log");
    let line = format!("{}{}\n", "x".repeat(20_000), "🙂文".repeat(8_000));
    let original = format!("skip\n{line}");
    for (encoding, raw) in [
        ("UTF-8", original.as_bytes().to_vec()),
        ("UTF-7", encode_utf7_with_bom(&original)),
        ("UTF-16BE", encode_utf16be(&original, true)),
    ] {
        fs::write(&path, &raw).unwrap();
        let hash = sha256_hex(&raw);
        for fast in [false, true] {
            let mut args = json!({"mode": "tail", "limit": 1, "fast": fast});
            let mut text = String::new();
            let mut pages = 0;
            loop {
                pages += 1;
                assert!(
                    pages <= 25,
                    "{encoding} tail stalled at byte {}",
                    text.len()
                );
                let (status, part) = session.read_content(&path, args.clone());
                assert_eq!(status["encoding"], encoding);
                if fast {
                    assert_window(&status, raw.len());
                } else {
                    assert_eq!(status["content_hash"], hash);
                    assert_eq!(status["start_line"], "2");
                    assert_eq!(status["end_line"], "2");
                }
                text.push_str(&part);
                if !resume(&mut args, &status, text.len()) {
                    break;
                }
            }
            assert!(pages > 1);
            assert_eq!(text, line);
            for (key, value) in [
                ("offset", json!(2)),
                ("limit", json!(2)),
                ("mode", json!("head")),
            ] {
                let mut changed = args.clone();
                changed[key] = value;
                assert_tool_error(&mut session, &path, changed, "continuation");
            }
            for (key, value) in [("offset", json!(false)), ("mode", json!("bad"))] {
                let mut invalid = args.clone();
                invalid[key] = value;
                invalid["absolute_file_path"] = json!(path);
                session.call_tool_invalid_params("read_content", invalid);
            }
            fs::rename(&path, ws.path(format!("rotated-{encoding}-{fast}"))).unwrap();
            fs::write(&path, &raw).unwrap();
            assert_tool_error(&mut session, &path, args, "continuation");
        }
    }
    fs::write(&path, vec![b'x'; 20_000]).unwrap();
    let (status, _) = session.read_content(&path, json!({}));
    fs::write(&path, vec![b'y'; 20_000]).unwrap();
    let args = json!({"continuation": status["continuation"]});
    assert_tool_error(&mut session, &path, args, "continuation");
    session.close_and_wait();
}

#[test]
fn test_fast_head_and_tail_late_codec_retry() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let mut original = vec![b'a'; 40_000];
    original.push(0x80);
    let path = ws.write_bytes("legacy.log", &original);
    let expected = format!("{}€", "a".repeat(40_000));
    let mut utf8_pages = 0;
    let mut checkpoint = Value::Null;
    for mode in ["head", "tail"] {
        let mut args = json!({"mode": mode, "fast": true, "limit": 1});
        let mut text = String::new();
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages <= 10);
            let (status, part) = session.read_content(&path, args.clone());
            assert_window(&status, original.len());
            text.push_str(&part);
            let more = resume(&mut args, &status, text.len());
            if status["encoding"] == "UTF-8" {
                assert_eq!(mode, "head");
                assert!(more);
                utf8_pages += 1;
                checkpoint = args.clone();
            } else {
                assert_eq!(status["encoding"], "windows-1252");
                assert_eq!(status["encoding_warning"], "inferred-read-only");
            }
            if !more {
                break;
            }
        }
        assert_eq!(text, expected);
    }
    assert!(utf8_pages > 0);
    let mut changed = checkpoint.clone();
    changed["limit"] = json!(2);
    assert_tool_error(&mut session, &path, changed, "continuation");
    let mut rewritten = original.clone();
    rewritten[32_000] = b'x';
    fs::write(&path, rewritten).unwrap();
    assert_tool_error(&mut session, &path, checkpoint, "continuation");

    fs::write(&path, ["é".as_bytes(), &original].concat()).unwrap();
    let mut args = json!({"mode": "head", "fast": true, "limit": 1});
    for _ in 0..utf8_pages {
        let (status, _) = session.read_content(&path, args.clone());
        assert_eq!(status["encoding"], "UTF-8");
        args["continuation"] = json!(status["continuation"]);
    }
    assert_tool_error(&mut session, &path, args, "fast=false");
    assert_tool_error(
        &mut session,
        &path,
        json!({"mode": "lines", "fast": true}),
        "head or tail",
    );
    session.close_and_wait();
}

#[test]
fn test_ranges_patterns_and_validation() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let mut folder = ws.root().to_path_buf();
    for _ in 0..6 {
        folder.push("long path ".repeat(5) + "ok");
    }
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("example.txt");
    for (total, data) in [("0", ""), ("1", "a\n")] {
        fs::write(&path, data).unwrap();
        let (fields, text) = session.read_content(&path, json!({"offset": 1000}));
        assert_eq!(fields["start_line"], "1000");
        assert_eq!(fields["end_line"], total);
        assert_eq!(fields["total_lines"], total);
        assert_eq!(fields["lines_returned"], "0");
        assert!(text.is_empty());
    }
    fs::write(&path, b"a\r\nb\nc\rd\ne\nf\ng\nA.*z\nend").unwrap();
    for (mode, start, end, expected) in [
        ("lines", "3", "4", "c\rd\ne\n"),
        ("head", "1", "2", "a\nb\n"),
        ("tail", "7", "8", "A.*z\nend"),
    ] {
        let args = json!({"mode": mode, "offset": 3, "limit": 2});
        let (status, text) = session.read_content(&path, args);
        assert_eq!(text, expected);
        assert_eq!(status["start_line"], start);
        assert_eq!(status["end_line"], end);
        assert_eq!(status["lines_returned"], "2");
        assert_eq!(status["total_lines"], "8");
        assert_eq!(
            status.get("offset").map(String::as_str),
            (mode != "lines").then_some("ignored")
        );
    }
    for (limit, start, expected) in [(6, "2", "b\nc\rd\ne\nf\ng\nA.*z\n"), (1, "7", "A.*z\n")] {
        let args = json!({"pattern": "A.*", "offset": 99, "limit": limit});
        let (status, text) = session.read_content(&path, args);
        assert_eq!(text, expected);
        assert_eq!(status["offset"], "ignored");
        assert_eq!(status["match_line"], "7");
        assert_eq!(status["start_line"], start);
        assert_eq!(status["end_line"], "7");
        assert_eq!(status["lines_returned"], limit.to_string());
    }
    assert_tool_error(&mut session, &path, json!({"pattern": "a.*"}), "not found");
    assert_tool_error(
        &mut session,
        Path::new("example.txt"),
        json!({}),
        "absolute",
    );
    assert_tool_error(
        &mut session,
        &ws.path("missing.txt"),
        json!({}),
        "File not found",
    );
    assert_tool_error(&mut session, ws.root(), json!({}), "regular file");
    for invalid in [
        json!({"fast": true}),
        json!({"mode": "semantic", "fast": true}),
        json!({"offset": 0}),
        json!({"limit": 0}),
        json!({"continuation": "bad"}),
    ] {
        assert!(!session.read_error(&path, invalid).is_empty());
    }
    for mut invalid in [
        json!({"mode": "bad"}),
        json!({"limit": -1}),
        json!({"fast": null}),
        json!({"fast": 1}),
        json!({"limit": true}),
        json!({"extra": false}),
    ] {
        invalid["absolute_file_path"] = json!(path);
        session.call_tool_invalid_params("read_content", invalid);
    }
    fs::write(&path, "a\u{2028}b\x0cc\r\nsecond\nlast").unwrap();
    for (line, expected) in [(1, "a\u{2028}b\x0cc\n"), (2, "second\n"), (3, "last")] {
        let (status, text) = session.read_content(&path, json!({"offset": line, "limit": 1}));
        assert_eq!(text, expected);
        assert_eq!(status["total_lines"], "3");
        assert_eq!(status["lines_returned"], "1");
        assert_eq!(status["end_line"], line.to_string());
    }
    for bytes in [b"GIF89aXYZ".as_slice(), b"%PDF-x", b"\x00\x01\x00\x03"] {
        fs::write(&path, bytes).unwrap();
        assert_tool_error(&mut session, &path, json!({}), "Binary");
    }
    session.close_and_wait();
}

#[test]
fn test_growth_and_midline_continuation_progress() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let original = "🙂".repeat(22_000);
    for fast in [false, true] {
        let path = ws.write_text("growing.log", &original);
        let mut args = json!({"mode": "head", "fast": fast});
        let (status, mut text) = session.read_content(&path, args.clone());
        assert!(resume(&mut args, &status, text.len()));
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"new data")
            .unwrap();
        if !fast {
            assert_tool_error(&mut session, &path, args, "continuation");
            continue;
        }
        assert_window(&status, original.len());
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages <= 20, "stalled at byte {}", text.len());
            let (fields, part) = session.read_content(&path, args.clone());
            assert_window(&fields, original.len());
            assert!(!part.is_empty());
            text.push_str(&part);
            if !resume(&mut args, &fields, text.len()) {
                break;
            }
        }
        assert_eq!(text, original);
    }
    session.close_and_wait();
}

#[test]
fn test_binary_signatures_vs_short_ascii_prefixes() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    for text in [
        "BM25 score = 1.0\n",
        "MZ_HEADER = true\n",
        "ID3,name,value\n",
        "RIFF_NOTES: ok\n",
        "BZh_config = 1\n",
    ] {
        let path = ws.write_text("sample.txt", text);
        let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
        assert!(matches!(overview.get("is_binary"), None | Some("false")));
        assert_eq!(overview.field("encoding"), "UTF-8");
        assert_eq!(overview.field("content_hash"), sha256_hex(text.as_bytes()));
        let (status, body) = session.read_content(&path, json!({}));
        assert_eq!(status["encoding"], "UTF-8");
        assert_eq!(body, text);
    }

    let mut bmp = [0u8; 26];
    bmp[..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&30u32.to_le_bytes());
    bmp[10..14].copy_from_slice(&26u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&12u32.to_le_bytes());
    bmp[18..26].copy_from_slice(&[1, 0, 1, 0, 1, 0, 24, 0]);
    let mut pe = [0u8; 68];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
    pe[64..].copy_from_slice(b"PE\0\0");
    for raw in [
        bmp.as_slice(),
        b"RIFF\x24\0\0\0WEBP",
        b"RIFF\x24\0\0\0WAVE",
        &pe,
        b"BZh91AY&SY",
        b"ID3\x04\0\0\0\0\0\x10",
    ] {
        let path = ws.write_bytes("blob.bin", raw);
        let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
        assert_eq!(overview.field("is_binary"), "true", "{raw:?}");
        assert_eq!(overview.field("binary_hint"), "signature");
        assert_eq!(overview.field("scope"), "sample");
        assert_tool_error(&mut session, &path, json!({}), "Binary signature");
    }
    session.close_and_wait();
}

#[test]
fn test_multiline_budget_clipping_recomputes_line_window_metadata() {
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn_with_env(&ws, &[("LARGEFILE_MAX_OUTPUT_BYTES", "900")]);
    let padding = "x".repeat(72);
    let rows: Vec<_> = (1..=40)
        .map(|i| format!("row {i:02} {padding}\n"))
        .collect();
    let path = ws.write_text("wide.txt", &rows.concat());
    for (mode, limit, first) in [("lines", 40, 1usize), ("tail", 30, 11)] {
        let expected = rows[first - 1..].concat();
        let mut args =
            json!({"absolute_file_path": path, "mode": mode, "offset": 1, "limit": limit});
        let mut received = String::new();
        let mut start = first;
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages <= 40);
            let page = session.call_tool_with_limit("read_content", args.clone(), 900);
            let body = if page.has("continuation") {
                page.body.strip_prefix("delivery=clipped\n").unwrap()
            } else {
                &page.body
            };
            assert!(!body.is_empty());
            let count = body.split_inclusive('\n').count();
            if pages == 1 {
                assert!(page.has("continuation"));
                assert!(count < limit);
            }
            assert_eq!(page.usize_field("start_line"), start);
            assert_eq!(page.usize_field("end_line"), start + count - 1);
            assert_eq!(page.usize_field("lines_returned"), count);
            assert_eq!(page.usize_field("total_lines"), 40);
            start += body.matches('\n').count();
            received.push_str(body);
            if !resume(&mut args, &page.status, received.len()) {
                break;
            }
        }
        assert_eq!(received, expected);
    }
    let path = ws.write_bytes("legacy.log", b"entry \xa9 one\nmarker \x80\n");
    let (status, text) = session.read_content(&path, json!({"pattern": "marker", "limit": 1}));
    assert_eq!(text, "marker €\n");
    assert_eq!(status["match_line"], "2");
    assert_eq!(status["encoding"], "windows-1252");
    assert_eq!(status["encoding_warning"], "inferred-read-only");
    session.close_and_wait();
}

#[test]
fn test_multiblock_mixed_newline_cross_tool_line_alignment() {
    const BLOCK: usize = 32 * 1024;
    let ws = TestWorkspace::new();
    let mut session = McpSession::spawn(&ws);
    let mut raw = String::new();
    for line in 1usize..=8_000 {
        let value = match line {
            4_200 => "connection-marker",
            7_950 => "HTTP-marker",
            _ => "ordinary",
        };
        let row = format!("{line:04} 文 {value:<44}");
        raw.push_str(&row);
        if line == 600 {
            raw.push_str(&"x".repeat(BLOCK - 1 - raw.len()));
        }
        raw.push_str(["\r\n", "\r", "\n"][line % 3]);
    }
    assert_eq!(&raw.as_bytes()[BLOCK - 1..=BLOCK], b"\r\n");
    assert!(raw.len() > 12 * BLOCK);
    let path = ws.write_text("mixed.log", &raw);
    let hash = sha256_hex(raw.as_bytes());
    let overview = session.call_tool("get_overview", json!({"absolute_file_path": path}));
    assert_eq!(overview.usize_field("file_size"), raw.len());
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<_> = normalized.split_inclusive('\n').collect();
    assert_eq!(overview.usize_field("total_lines"), lines.len());
    assert_eq!(overview.field("content_hash"), hash);
    for marker in ["connection-marker", "HTTP-marker"] {
        let index = lines.iter().position(|s| s.contains(marker)).unwrap();
        let line = index + 1;
        let expected = lines[index];
        let column = expected.split_once(marker).unwrap().0.chars().count() + 1;
        let search = session.call_tool(
            "search",
            json!({"paths": [path], "mode": "literal", "pattern": marker, "locations_only": true}),
        );
        assert_eq!(search.field("scope"), "complete");
        assert_eq!(search.usize_field("total_matches"), 1);
        assert_eq!(search.usize_field("shown"), 1);
        assert_eq!(
            search.body.lines().nth(1).unwrap(),
            format!("{line}:{column}")
        );
        for args in [
            json!({"offset": line, "limit": 1}),
            json!({"pattern": marker, "limit": 1}),
        ] {
            let matched = args.get("pattern").is_some();
            let (status, text) = session.read_content(&path, args);
            assert_eq!(text, expected);
            assert_eq!(status["start_line"], line.to_string());
            assert_eq!(status["end_line"], line.to_string());
            assert_eq!(status["lines_returned"], "1");
            assert_eq!(status["total_lines"], lines.len().to_string());
            assert_eq!(status["content_hash"], hash);
            if matched {
                assert_eq!(status["match_line"], line.to_string());
            }
        }
    }
    session.close_and_wait();
}
