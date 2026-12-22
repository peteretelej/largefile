use std::{ops::ControlFlow, sync::Arc};

use tree_sitter::{Language, Node, ParseOptions, Parser};

use crate::server::Work;

use super::{Name, Symbol};

pub fn grammar(ext: &str) -> Option<Language> {
    let language = match ext {
        "py" => tree_sitter_python::LANGUAGE,
        "js" | "jsx" => tree_sitter_javascript::LANGUAGE,
        "ts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX,
        "rs" => tree_sitter_rust::LANGUAGE,
        "go" => tree_sitter_go::LANGUAGE,
        "java" => tree_sitter_java::LANGUAGE,
        "cs" => tree_sitter_c_sharp::LANGUAGE,
        "ps1" | "psm1" => tree_sitter_powershell::LANGUAGE,
        "sh" | "bash" => tree_sitter_bash::LANGUAGE,
        "c" | "h" => tree_sitter_c::LANGUAGE,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => tree_sitter_cpp::LANGUAGE,
        "rb" => tree_sitter_ruby::LANGUAGE,
        "php" => tree_sitter_php::LANGUAGE_PHP,
        "kt" | "kts" => tree_sitter_kotlin_ng::LANGUAGE,
        _ => return None,
    };
    Some(language.into())
}

pub fn outline(
    text: &str,
    ext: &str,
    language: Language,
    work: &Work<'_>,
) -> Result<Vec<Symbol>, &'static str> {
    let source = Arc::<str>::from(text);
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|_| "grammar_unavailable")?;
    let mut check = |_: &tree_sitter::ParseState| {
        if work.check().is_err() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let tree = parser
        .parse_with_options(
            &mut |i, _| text.as_bytes().get(i..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut check)),
        )
        .ok_or("parse_interrupted")?;
    if tree.root_node().has_error() {
        return Err("syntax_error");
    }
    let mut cursor = tree.walk();
    // Tree-sitter walks back to the root to recover depth and parent.
    let mut ancestors: Vec<(Node, Option<usize>)> = Vec::new();
    let mut items = Vec::new();
    loop {
        work.check()?;
        let node = cursor.node();
        let parent = ancestors.last().and_then(|&(_, index)| index);
        let mut enclosing = parent;
        let mut emit = |(kind, label, name): Definition<'_>| {
            if items.len() == super::MAX_SYMBOLS {
                return Err("symbol_limit");
            }
            let first = node.start_position().row as u64 + 1;
            let end = node.end_position();
            let last = (end.row as u64 + u64::from(end.column != 0)).max(first);
            if !matches!(kind, "import" | "prototype") {
                enclosing = Some(items.len());
            }
            items.push(Symbol {
                first,
                last,
                kind,
                label,
                name: name.map(|name| Name::source(&source, name)),
                parent,
            });
            Ok(())
        };
        if node.kind() == "declaration" {
            for part in node.children_by_field_name("declarator", &mut node.walk()) {
                work.check()?;
                if let Some(name) = declarator(part, node.kind())
                    && let Some(text) = source.get(name.byte_range())
                {
                    emit(named("prototype", "", text, "()"))?;
                }
            }
        } else if node.is_named()
            && let Some(item) = definition(node, ancestors.last().map(|&(n, _)| n), &source, ext)
        {
            emit(item)?;
        }
        if cursor.goto_first_child() {
            ancestors.push((node, enclosing));
        } else {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Ok(items);
                }
                ancestors.pop();
            }
        }
    }
}

fn declarator<'a>(mut node: Node<'a>, owner: &str) -> Option<Node<'a>> {
    let typedef = owner == "type_definition";
    let prototype = owner == "declaration";
    let mut function = false;
    loop {
        match node.kind() {
            "pointer_declarator" | "reference_declarator" if !function => (),
            "parenthesized_declarator" if !prototype && !typedef => (),
            "function_declarator" if !typedef && !function => function = true,
            "identifier" | "type_identifier" if typedef => return Some(node),
            "identifier"
            | "field_identifier"
            | "qualified_identifier"
            | "operator_name"
            | "destructor_name"
                if function =>
            {
                return Some(node);
            }
            _ => return None,
        }
        node = node.child_by_field_name("declarator").or_else(|| {
            node.named_children(&mut node.walk())
                .find(|c| c.kind() != "comment")
        })?;
    }
}

type Definition<'a> = (&'static str, String, Option<&'a str>);

fn named<'a>(kind: &'static str, prefix: &str, name: &'a str, suffix: &str) -> Definition<'a> {
    let label = format!("{prefix}{}{suffix}", super::label(name));
    (kind, label, Some(name))
}

fn prefixed_label<'a>(kind: &'static str, name: Option<&'a str>) -> Definition<'a> {
    match name {
        Some(name) => named(kind, &format!("{kind} "), name, ""),
        None => ("anonymous", kind.into(), None),
    }
}

fn definition<'a, 'text>(
    node: Node<'a>,
    parent: Option<Node<'a>>,
    text: &'text str,
    ext: &str,
) -> Option<Definition<'text>> {
    let name = |n: Node<'a>| text.get(n.byte_range());
    let child = |kinds: &[&str]| {
        node.named_children(&mut node.walk())
            .find(|c| kinds.contains(&c.kind()))
    };
    let field = || node.child_by_field_name("name").and_then(name);
    let title = || {
        field().or_else(|| {
            child(&[
                "identifier",
                "name",
                "constant",
                "type_identifier",
                "simple_name",
                "namespace_identifier",
            ])
            .and_then(name)
        })
    };
    let kind = node.kind();
    let declarator_name =
        || declarator(node.child_by_field_name("declarator")?, kind).and_then(name);
    let definition = match kind {
        "function_definition" if ext == "py" => named("function", "def ", title()?, "()"),
        "function_definition" if ext == "php" => named("function", "function ", title()?, "()"),
        "function_definition" if matches!(ext, "sh" | "bash") => named(
            "function",
            "",
            field().or_else(|| child(&["word"]).and_then(name))?,
            "()",
        ),
        "function_definition" => match declarator_name() {
            Some(name) => named("function", "", name, "()"),
            None => ("anonymous", "()".into(), None),
        },
        "type_definition" => prefixed_label("typedef", declarator_name()),
        "function_declaration" => {
            let keyword = match ext {
                "go" => "func",
                "kt" | "kts" => "fun",
                _ => "function",
            };
            named("function", &format!("{keyword} "), title()?, "()")
        }
        "function_item" => named("function", "fn ", title()?, "()"),
        "function_statement" => named(
            "function",
            "function ",
            child(&["function_name"]).and_then(name)?,
            "",
        ),
        "method_definition" => named(
            "method",
            "def ",
            field().or_else(|| child(&["property_identifier", "identifier"]).and_then(name))?,
            "()",
        ),
        "method_declaration" | "class_method_definition" => named("method", "", title()?, "()"),
        "constructor_declaration" => named("constructor", "constructor ", title()?, "()"),
        "method" => named("method", "def ", title()?, ""),
        "singleton_method" => named(
            "method",
            &format!(
                "def {}.",
                super::label(name(node.child_by_field_name("object")?)?)
            ),
            field()?,
            "",
        ),
        "arrow_function" => {
            let parent = parent?;
            let variable = if parent.kind() == "variable_declarator" {
                parent.child_by_field_name("name")
            } else {
                None
            };
            match variable.and_then(|node| name(node).map(|name| (node, name))) {
                Some((node, name)) => {
                    let label = format!("const {}()", super::label(name));
                    (
                        "function",
                        label,
                        (node.kind() == "identifier").then_some(name),
                    )
                }
                None => ("anonymous", "const ()".into(), None),
            }
        }
        "import_statement" | "import_from_statement" => (
            "import",
            text.get(node.byte_range())?.chars().take(50).collect(),
            None,
        ),
        "impl_item" => ("impl", "impl block".into(), None),
        "class_declaration"
            if matches!(ext, "kt" | "kts")
                && node
                    .children(&mut node.walk())
                    .any(|c| c.kind() == "interface") =>
        {
            named("interface", "interface ", title()?, "")
        }
        "class_definition" | "class_declaration" | "class_statement" | "class" => {
            prefixed_label("class", title())
        }
        "module" => named("module", "module ", title()?, ""),
        "struct_item" | "struct_declaration" => named("struct", "struct ", title()?, ""),
        "enum_item" | "enum_declaration" | "enum_statement" => named("enum", "enum ", title()?, ""),
        "type_spec" if ext == "go" => {
            let kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                Some("struct_type") => "struct",
                Some("interface_type") => "interface",
                _ => return None,
            };
            named(kind, &format!("{kind} "), title()?, "")
        }
        "class_specifier" | "enum_specifier" | "struct_specifier" => {
            node.child_by_field_name("body")?;
            let prefix = match kind {
                "class_specifier" => "class",
                "enum_specifier" => "enum",
                _ => "struct",
            };
            prefixed_label(prefix, title())
        }
        "namespace_definition" => prefixed_label("namespace", title()),
        "annotation_type_declaration" => named("annotation_type", "@interface ", title()?, ""),
        "interface_declaration" => named("interface", "interface ", title()?, ""),
        "trait_item" | "trait_declaration" => named("trait", "trait ", title()?, ""),
        "object_declaration" => named("object", "object ", title()?, ""),
        "record_declaration" => named("record", "record ", title()?, ""),
        "class_property_definition" | "property_declaration" => {
            if matches!(ext, "kt" | "kts")
                && parent.is_some_and(|p| matches!(p.kind(), "block" | "lambda_literal"))
            {
                return None;
            }
            let property = child(&["variable_declaration", "property_element"])
                .and_then(|c| c.child_by_field_name("name").or_else(|| c.named_child(0)))
                .and_then(name)
                .or_else(field)
                .or_else(|| child(&["identifier", "variable", "name"]).and_then(name))?;
            named("property", "property ", property, "")
        }
        _ => return None,
    };
    Some(definition)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::enclosing;

    #[test]
    fn cancellation_interrupts_parsing_before_traversal() {
        let input = "fn sample() {}\n".repeat(2000);
        let work = Work::for_test(&|| true);
        let result = outline(&input, "rs", grammar("rs").unwrap(), &work);
        assert_eq!(result.err(), Some("parse_interrupted"));
    }

    #[test]
    fn go_structs_and_interfaces_appear_in_outline() {
        let source = r#"package demo

type Daemon struct {
    ID string
}

type Runner interface {
    Run() error
}

type (
    Box[T any] struct {
        Value T
    }
    Closer interface {
        Close() error
    }
    Alias = string
    Count int
)
"#;
        let work = Work::for_test(&|| false);
        let symbols = outline(source, "go", grammar("go").unwrap(), &work).unwrap();
        let summary: Vec<_> = symbols
            .iter()
            .map(|s| (s.kind, s.label.as_str(), s.first, s.last))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("struct", "struct Daemon", 3, 5),
                ("interface", "interface Runner", 7, 9),
                ("struct", "struct Box", 12, 14),
                ("interface", "interface Closer", 15, 17),
            ]
        );

        let daemon = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/test_data/go/docker-daemon.go"
        ))
        .unwrap();
        let daemon_symbols = outline(&daemon, "go", grammar("go").unwrap(), &work).unwrap();
        assert!(daemon_symbols.iter().any(|s| s.kind == "struct"
            && s.label == "struct Daemon"
            && s.first == 99
            && s.last == 155));
    }

    #[test]
    fn rust_enums_and_traits_appear_in_outline() {
        let source = r#"enum Color {
    Red,
    Blue,
}

trait Runner {
    fn run(&self) {
        let _ = 1;
    }
}

struct Worker;

impl Runner for Worker {
    fn run(&self) {}
}
"#;
        let work = Work::for_test(&|| false);
        let symbols = outline(source, "rs", grammar("rs").unwrap(), &work).unwrap();
        let summary: Vec<_> = symbols
            .iter()
            .map(|s| (s.kind, s.label.as_str(), s.first, s.last, s.parent))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("enum", "enum Color", 1, 4, None),
                ("trait", "trait Runner", 6, 10, None),
                ("function", "fn run()", 7, 9, Some(1)),
                ("struct", "struct Worker", 12, 12, None),
                ("impl", "impl block", 14, 16, None),
                ("function", "fn run()", 15, 15, Some(4)),
            ]
        );
    }

    #[test]
    fn v050_language_outlines_parents_extensions_and_broken_syntax() {
        let work = Work::for_test(&|| false);
        let parse_fixture = |rel: &str, ext: &str| -> Vec<Symbol> {
            let path = format!("{}/tests/test_data/{rel}", env!("CARGO_MANIFEST_DIR"));
            let text = std::fs::read_to_string(path).unwrap();
            outline(&text, ext, grammar(ext).unwrap(), &work).unwrap()
        };
        fn summary(items: &[Symbol]) -> Vec<(&'static str, &str, u64)> {
            items
                .iter()
                .map(|s| (s.kind, s.label.as_str(), s.first))
                .collect()
        }

        let cs = parse_fixture("csharp/inventory-service.cs", "cs");
        assert_eq!(
            summary(&cs),
            vec![
                ("interface", "interface IStockSource", 7),
                ("method", "Value()", 9),
                ("record", "record StockReceipt", 12),
                ("struct", "struct Dimension", 14),
                ("enum", "enum Availability", 20),
                ("class", "class InventoryService", 22),
                ("property", "property Location", 24),
                ("constructor", "constructor InventoryService()", 28),
                ("method", "Value()", 33),
                ("method", "Receive()", 38),
            ]
        );
        assert_eq!(enclosing(&cs, 35, 1).unwrap().label, "Value()");
        assert_eq!(
            enclosing(&cs, 35, 2).unwrap().label,
            "class InventoryService"
        );

        let ps1 = parse_fixture("powershell/deploy-pipeline.ps1", "ps1");
        assert_eq!(
            summary(&ps1),
            vec![
                ("function", "function Resolve-Target", 5),
                ("function", "function Publish-Artifact", 10),
                ("enum", "enum ReleaseStage", 16),
                ("class", "class DeployPlan", 18),
                ("property", "property $Stage", 19),
                ("method", "Render()", 21),
            ]
        );
        let ps_method = enclosing(&ps1, 22, 1).unwrap();
        assert_eq!(
            (ps_method.label.as_str(), ps_method.first, ps_method.last),
            ("Render()", 21, 23)
        );
        assert_eq!(enclosing(&ps1, 22, 2).unwrap().label, "class DeployPlan");

        let c_items = parse_fixture("c/geometry.c", "c");
        assert_eq!(
            summary(&c_items),
            vec![
                ("struct", "struct Point", 3),
                ("struct", "struct Shape", 8),
                ("enum", "enum Kind", 13),
                ("function", "distance_squared()", 15),
                ("function", "count_edges()", 21),
                ("function", "main()", 25),
            ]
        );
        let c_main = enclosing(&c_items, 26, 1).unwrap();
        assert_eq!(
            (c_main.label.as_str(), c_main.first, c_main.last),
            ("main()", 25, 30)
        );

        let cpp = parse_fixture("cpp/greeter.cpp", "cpp");
        assert_eq!(
            summary(&cpp),
            vec![
                ("namespace", "namespace demo", 4),
                ("class", "class Greeter", 6),
                ("function", "Greeter()", 8),
                ("function", "greet()", 10),
                ("struct", "struct Metrics", 18),
                ("function", "record()", 22),
            ]
        );
        assert_eq!(enclosing(&cpp, 11, 1).unwrap().label, "greet()");
        assert_eq!(enclosing(&cpp, 11, 2).unwrap().label, "class Greeter");
        assert_eq!(enclosing(&cpp, 11, 3).unwrap().label, "namespace demo");

        let rb = parse_fixture("ruby/task-runner.rb", "rb");
        assert_eq!(
            summary(&rb),
            vec![
                ("module", "module Jobs", 3),
                ("class", "class TaskRunner", 4),
                ("method", "def initialize", 7),
                ("method", "def add", 11),
                ("method", "def self.merge", 15),
            ]
        );
        assert_eq!(enclosing(&rb, 12, 1).unwrap().label, "def add");
        assert_eq!(enclosing(&rb, 12, 2).unwrap().label, "class TaskRunner");
        assert_eq!(enclosing(&rb, 12, 3).unwrap().label, "module Jobs");

        let php = parse_fixture("php/order-repository.php", "php");
        assert_eq!(
            summary(&php),
            vec![
                ("namespace", "namespace Store", 3),
                ("interface", "interface OrderSource", 5),
                ("method", "all()", 7),
                ("trait", "trait Timestamped", 10),
                ("method", "stamp()", 12),
                ("class", "class OrderRepository", 18),
                ("property", "property $orders", 22),
                ("method", "add()", 24),
                ("method", "all()", 29),
                ("function", "function make_repository()", 35),
            ]
        );
        assert_eq!(enclosing(&php, 26, 1).unwrap().label, "add()");
        assert_eq!(
            enclosing(&php, 26, 2).unwrap().label,
            "class OrderRepository"
        );

        let kt = parse_fixture("kotlin/shape-utils.kt", "kt");
        assert_eq!(
            summary(&kt),
            vec![
                ("interface", "interface Surface", 3),
                ("function", "fun area()", 4),
                ("class", "class Rect", 7),
                ("function", "fun area()", 8),
                ("object", "object Registry", 11),
                ("property", "property created", 12),
                ("class", "class Kind", 15),
                ("function", "fun describe()", 17),
            ]
        );

        // Secondary extensions: .psm1, .bash, and C++ header/source aliases.
        let psm1 = outline(
            "function Test-Module { 1 }\n",
            "psm1",
            grammar("psm1").unwrap(),
            &work,
        )
        .unwrap();
        assert_eq!(
            summary(&psm1),
            vec![("function", "function Test-Module", 1)]
        );

        let bash = parse_fixture("bash/backup-runner.sh", "bash");
        assert_eq!(
            summary(&bash),
            vec![
                ("function", "make_stamp()", 6),
                ("function", "rotate_backups()", 10),
                ("function", "copy_database()", 15),
            ]
        );

        for ext in ["cc", "cxx", "hpp", "hh", "hxx"] {
            let items = outline(
                "namespace pkg { struct Item { int id() { return 1; } }; }\n",
                ext,
                grammar(ext).unwrap(),
                &work,
            )
            .unwrap();
            assert_eq!(
                summary(&items),
                vec![
                    ("namespace", "namespace pkg", 1),
                    ("struct", "struct Item", 1),
                    ("function", "id()", 1),
                ],
                "{ext}"
            );
        }

        // Java @interface, enum, and constructor AST extraction.
        let java = outline(
            "@interface Transactional {\n    int timeout() default 0;\n}\nenum Status { OK, FAIL }\nclass Service {\n    Service(int id) {}\n}\n",
            "java",
            grammar("java").unwrap(),
            &work,
        )
        .unwrap();
        assert_eq!(
            summary(&java),
            vec![
                ("annotation_type", "@interface Transactional", 1),
                ("enum", "enum Status", 4),
                ("class", "class Service", 5),
                ("constructor", "constructor Service()", 6),
            ]
        );
        assert_eq!(java[3].parent, Some(2));

        // 8-grammar broken syntax table.
        for (ext, broken) in [
            ("cs", "class Broken {\n    void Method(:\n}\n"),
            (
                "ps1",
                "function Broken-Thing {\n    Write-Output (unterminated\n",
            ),
            ("sh", "function broken() {\n  echo \"unterminated\n"),
            ("c", "int broken(:\n"),
            ("cpp", "class Broken {\n  int method(:\n};\n"),
            ("rb", "def broken(:\n  1\nend\n"),
            ("php", "<?php\nclass Broken {\n    function broken(:\n"),
            ("kt", "fun broken(:\n"),
        ] {
            assert_eq!(
                outline(broken, ext, grammar(ext).unwrap(), &work).err(),
                Some("syntax_error"),
                "{ext}"
            );
        }
    }

    #[test]
    fn declarators_name_precedence_ruby_receivers_kotlin_properties_and_preprocessors() {
        let work = Work::for_test(&|| false);
        let parse = |ext: &str, src: &str| outline(src, ext, grammar(ext).unwrap(), &work).unwrap();
        fn summary(items: &[Symbol]) -> Vec<(&'static str, &str, u64, u64)> {
            items
                .iter()
                .map(|s| (s.kind, s.label.as_str(), s.first, s.last))
                .collect()
        }

        // Declarations immediately after C #include/#define and inside C# #region.
        for c_src in [
            "#include <stdio.h>\nint add(int a, int b) {\n    return a + b;\n}\n",
            "#define LIMIT 8\nint add(int a, int b) {\n    return a + LIMIT;\n}\n",
        ] {
            let items = parse("c", c_src);
            let enc = enclosing(&items, 2, 1).unwrap();
            assert_eq!((enc.label.as_str(), enc.first, enc.last), ("add()", 2, 4));
        }
        let cs_region = parse(
            "cs",
            "#region Helpers\nclass Util {\n    int X() => 1;\n}\n#endregion\n",
        );
        let cs_enc = enclosing(&cs_region, 2, 1).unwrap();
        assert_eq!(
            (cs_enc.label.as_str(), cs_enc.first, cs_enc.last),
            ("class Util", 2, 4)
        );
        assert_eq!(enclosing(&cs_region, 3, 2).unwrap().label, "class Util");

        // C/C++ reference return types, prototypes, pointer/reference typedefs, parenthesized declarators, and fn-ptr exclusions.
        let cpp = parse(
            "hpp",
            "int& /* ref */ get_ref(int& x) {\n    return x;\n}\nint& proto_ref(int& x);\ntypedef int& IntRef;\nint (paren_func)(int x) {\n    return x;\n}\nnamespace util {\n    int count(const char *text);\n    int use_count() { return 0; }\n}\n",
        );
        assert_eq!(
            summary(&cpp),
            vec![
                ("function", "get_ref()", 1, 3),
                ("prototype", "proto_ref()", 4, 4),
                ("typedef", "typedef IntRef", 5, 5),
                ("function", "paren_func()", 6, 8),
                ("namespace", "namespace util", 9, 12),
                ("prototype", "count()", 10, 10),
                ("function", "use_count()", 11, 11),
            ]
        );
        assert_eq!(enclosing(&cpp, 11, 2).unwrap().label, "namespace util");

        let c_hdr = parse(
            "h",
            "typedef int StatusCode;\ntypedef char *Buffer;\nint count(const char *text);\nvoid reset(void);\nvoid *(*factory)(int x);\nvoid (*cb)(int x);\ntypedef void (*handler)(int x);\n",
        );
        let visible_c_hdr: Vec<_> = c_hdr
            .into_iter()
            .filter(|s| s.kind != "anonymous")
            .collect();
        assert_eq!(
            summary(&visible_c_hdr),
            vec![
                ("typedef", "typedef StatusCode", 1, 1),
                ("typedef", "typedef Buffer", 2, 2),
                ("prototype", "count()", 3, 3),
                ("prototype", "reset()", 4, 4),
            ]
        );

        // C# field("name") precedence over custom return type + class declaration-line enclosing.
        let cs = parse(
            "cs",
            "public class Repo {\n    public User Current { get; }\n    public User Load(int id) {\n        return null;\n    }\n}\n",
        );
        assert_eq!(
            summary(&cs),
            vec![
                ("class", "class Repo", 1, 6),
                ("property", "property Current", 2, 2),
                ("method", "Load()", 3, 5),
            ]
        );
        let cs_decl = enclosing(&cs, 1, 1).unwrap();
        assert_eq!(
            (cs_decl.label.as_str(), cs_decl.first, cs_decl.last),
            ("class Repo", 1, 6)
        );

        // Ruby setters, operators, singleton receivers, qualified names, and class/module decl-line enclosing.
        let rb_methods = parse(
            "rb",
            "class C\n  def value=(x)\n    @v = x\n  end\n  def [](i)\n    @v[i]\n  end\n  def worker.run\n    1\n  end\n  def self.other\n    2\n  end\nend\n",
        );
        assert_eq!(
            summary(&rb_methods),
            vec![
                ("class", "class C", 1, 14),
                ("method", "def value=", 2, 4),
                ("method", "def []", 5, 7),
                ("method", "def worker.run", 8, 10),
                ("method", "def self.other", 11, 13),
            ]
        );
        assert_eq!(enclosing(&rb_methods, 1, 1).unwrap().label, "class C");
        assert_eq!(
            enclosing(&rb_methods, 9, 1).unwrap().label,
            "def worker.run"
        );

        let rb_qual = parse(
            "rb",
            "module M::N\n  class A::B\n    def m\n    end\n  end\nend\n",
        );
        assert_eq!(
            summary(&rb_qual),
            vec![
                ("module", "module M::N", 1, 6),
                ("class", "class A::B", 2, 5),
                ("method", "def m", 3, 4),
            ]
        );
        let mod_decl = enclosing(&rb_qual, 1, 1).unwrap();
        assert_eq!(
            (mod_decl.label.as_str(), mod_decl.first, mod_decl.last),
            ("module M::N", 1, 6)
        );
        assert_eq!(enclosing(&rb_qual, 3, 1).unwrap().label, "def m");
        assert_eq!(enclosing(&rb_qual, 3, 2).unwrap().label, "class A::B");
        assert_eq!(enclosing(&rb_qual, 3, 3).unwrap().label, "module M::N");

        // Kotlin property enclosing and lambda-local val exclusion.
        let kt = parse(
            "kt",
            "class Config {\n    val host = defaultHost\n    var cache: String? = null\n    fun area(): Int {\n        val f = {\n            val inner = 5\n            inner\n        }\n        return f()\n    }\n}\n",
        );
        assert_eq!(
            summary(&kt),
            vec![
                ("class", "class Config", 1, 11),
                ("property", "property host", 2, 2),
                ("property", "property cache", 3, 3),
                ("function", "fun area()", 4, 10),
            ]
        );
        let kt_prop = enclosing(&kt, 2, 1).unwrap();
        assert_eq!(
            (kt_prop.label.as_str(), kt_prop.first, kt_prop.last),
            ("property host", 2, 2)
        );
        let kt_lambda = enclosing(&kt, 6, 1).unwrap();
        assert_eq!(
            (kt_lambda.label.as_str(), kt_lambda.first, kt_lambda.last),
            ("fun area()", 4, 10)
        );
    }
}
