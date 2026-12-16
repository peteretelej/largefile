use std::ops::ControlFlow;

use tree_sitter::{Language, Node, ParseOptions, Parser};

use crate::server::Work;

use super::Symbol;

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
        if node.is_named()
            && let Some((kind, label)) =
                definition(node, ancestors.last().map(|&(n, _)| n), text, ext)
        {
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
                parent,
            });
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

fn declarator(mut node: Node<'_>) -> Option<Node<'_>> {
    let typedef = node.kind() == "type_definition";
    let prototype = node.kind() == "declaration";
    node = node.child_by_field_name("declarator")?;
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

fn prefixed_label(kind: &'static str, name: Option<String>) -> (&'static str, String) {
    match name {
        Some(name) => (kind, format!("{kind} {name}")),
        None => ("anonymous", kind.into()),
    }
}

fn definition<'a>(
    node: Node<'a>,
    parent: Option<Node<'a>>,
    text: &str,
    ext: &str,
) -> Option<(&'static str, String)> {
    let name = |n: Node<'a>| text.get(n.byte_range()).map(super::label);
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
    let (category, label) = match kind {
        "function_definition" if ext == "py" => ("function", format!("def {}()", title()?)),
        "function_definition" if ext == "php" => ("function", format!("function {}()", title()?)),
        "function_definition" if matches!(ext, "sh" | "bash") => (
            "function",
            format!("{}()", field().or_else(|| child(&["word"]).and_then(name))?),
        ),
        "function_definition" => match declarator(node).and_then(name) {
            Some(name) => ("function", format!("{name}()")),
            None => ("anonymous", "()".into()),
        },
        "declaration" => ("prototype", format!("{}()", name(declarator(node)?)?)),
        "type_definition" => prefixed_label("typedef", declarator(node).and_then(name)),
        "function_declaration" => {
            let keyword = match ext {
                "go" => "func",
                "kt" | "kts" => "fun",
                _ => "function",
            };
            ("function", format!("{keyword} {}()", title()?))
        }
        "function_item" => ("function", format!("fn {}()", title()?)),
        "function_statement" => (
            "function",
            format!("function {}", child(&["function_name"]).and_then(name)?),
        ),
        "method_definition" => (
            "method",
            format!(
                "def {}()",
                field().or_else(|| child(&["property_identifier", "identifier"]).and_then(name))?
            ),
        ),
        "method_declaration" | "class_method_definition" => ("method", format!("{}()", title()?)),
        "constructor_declaration" => ("constructor", format!("constructor {}()", title()?)),
        "method" => ("method", format!("def {}", title()?)),
        "singleton_method" => (
            "method",
            format!(
                "def {}.{}",
                name(node.child_by_field_name("object")?)?,
                field()?
            ),
        ),
        "arrow_function" => {
            let parent = parent?;
            let variable = if parent.kind() == "variable_declarator" {
                parent.child_by_field_name("name").and_then(name)
            } else {
                None
            };
            match variable {
                Some(name) => ("function", format!("const {name}()")),
                None => ("anonymous", "const ()".into()),
            }
        }
        "import_statement" | "import_from_statement" => (
            "import",
            text.get(node.byte_range())?.chars().take(50).collect(),
        ),
        "impl_item" => ("impl", "impl block".into()),
        "class_declaration"
            if matches!(ext, "kt" | "kts")
                && node
                    .children(&mut node.walk())
                    .any(|c| c.kind() == "interface") =>
        {
            ("interface", format!("interface {}", title()?))
        }
        "class_definition" | "class_declaration" | "class_statement" | "class" => {
            prefixed_label("class", title())
        }
        "module" => ("module", format!("module {}", title()?)),
        "struct_item" | "struct_declaration" => ("struct", format!("struct {}", title()?)),
        "enum_declaration" | "enum_statement" => ("enum", format!("enum {}", title()?)),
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
        "annotation_type_declaration" => ("annotation_type", format!("@interface {}", title()?)),
        "interface_declaration" => ("interface", format!("interface {}", title()?)),
        "trait_declaration" => ("trait", format!("trait {}", title()?)),
        "object_declaration" => ("object", format!("object {}", title()?)),
        "record_declaration" => ("record", format!("record {}", title()?)),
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
            ("property", format!("property {property}"))
        }
        _ => return None,
    };
    Some((category, label))
}

#[test]
fn cancellation_interrupts_parsing_before_traversal() {
    let input = "fn sample() {}\n".repeat(2000);
    let work = Work::for_test(&|| true);
    let result = outline(&input, "rs", grammar("rs").unwrap(), &work);
    assert_eq!(result.err(), Some("parse_interrupted"));
}
