use openidea_plugin::indexing::{Alias, Anchor, Document, DocumentIndexer, Edges};
use openidea_plugin::{Error, Invocation, Plugin, Position, Range, register_plugin};

use tree_sitter::{Node, Parser};

struct Wiring {
    parser: Parser,
}

impl Default for Wiring {
    fn default() -> Self {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_kotlin_ng::LANGUAGE.into())
            .expect("compatible Kotlin grammar");
        Self { parser }
    }
}

impl Plugin for Wiring {
    fn run_command(
        &mut self,
        id: &str,
        _: &Invocation,
        _: Option<&str>,
    ) -> Result<Option<String>, Error> {
        Err(Error::NotFound(id.into()))
    }
}

// Fixed keys isolate the host tests from Phase 1 name and overload resolution.
const FACTORIES: &[&str] = &["direct", "choose", "chained", "modular", "mixed"];

fn child<'a>(parent: Node<'a>, kind: &str) -> Option<Node<'a>> {
    parent
        .named_children(&mut parent.walk())
        .find(|node| node.kind() == kind)
}

fn anchor(key: String, node: Node, source: &str) -> Anchor {
    fn position(byte: usize, point: tree_sitter::Point, source: &str) -> Position {
        Position {
            line: point.row as u32,
            character: source[byte - point.column..byte].encode_utf16().count() as u32,
        }
    }
    Anchor {
        key,
        range: Range {
            start: position(node.start_byte(), node.start_position(), source),
            end: position(node.end_byte(), node.end_position(), source),
        },
    }
}

fn alias(from: &str, to: &str) -> Alias {
    Alias {
        prefix: format!("{from}#"),
        target: format!("{to}#"),
    }
}

impl DocumentIndexer for Wiring {
    fn index(&mut self, doc: &Document) -> Edges {
        let mut edges = Edges::default();
        let source = doc.text.as_str();
        let Some(tree) = self.parser.parse(source, None) else {
            return edges;
        };
        let root = tree.root_node();
        let text = |node: Node| &source[node.byte_range()];
        if child(root, "package_header")
            .and_then(|n| child(n, "qualified_identifier"))
            .map(text)
            != Some("lety.wiring.spike")
        {
            return edges;
        }
        for node in root.named_children(&mut root.walk()) {
            match node.kind() {
                "function_declaration" => {
                    let Some(name) = node.child_by_field_name("name").map(text) else {
                        continue;
                    };
                    if !FACTORIES.contains(&name) {
                        continue;
                    }
                    let Some(param) = child(node, "function_value_parameters")
                        .and_then(|n| child(n, "parameter"))
                        .and_then(|n| child(n, "identifier"))
                    else {
                        continue;
                    };
                    edges
                        .markers
                        .push(anchor(format!("{name}#{}", text(param)), param, source));
                    if name == "mixed" {
                        edges.aliases.push(alias("mixed", "slot"));
                    }
                }
                "property_declaration" => {
                    let Some(call) = child(node, "call_expression") else {
                        continue;
                    };
                    let Some(name) = child(call, "identifier").map(text) else {
                        continue;
                    };
                    if !FACTORIES.contains(&name) {
                        continue;
                    }
                    let Some(arg) =
                        child(call, "value_arguments").and_then(|n| child(n, "value_argument"))
                    else {
                        continue;
                    };
                    let Some(value) = arg.named_child(arg.named_child_count().saturating_sub(1))
                    else {
                        continue;
                    };
                    let key = match name {
                        "chained" => {
                            edges.aliases.extend([
                                alias("chained", "positional"),
                                alias("positional", "impl"),
                            ]);
                            "impl"
                        }
                        "mixed" if arg.named_child_count() == 1 => "slot",
                        _ => name,
                    };
                    edges
                        .definitions
                        .push(anchor(format!("{key}#input"), value, source));
                }
                _ => {}
            }
        }
        edges
    }
}

register_plugin!(Wiring, indexing);

#[cfg(test)]
mod tests {
    use super::*;

    fn index(text: &str) -> Edges {
        Wiring::default().index(&Document {
            text: text.into(),
            path: "fixture.kt".into(),
            symbols: vec![],
        })
    }

    #[test]
    fn fixtures_publish_expected_keys_and_ranges() {
        let factory = index(include_str!(
            "../fixtures/spike/factory/src/main/kotlin/Factory.kt"
        ));
        assert_eq!(factory.markers.len(), 5);
        let app = index(include_str!(
            "../fixtures/spike/app/src/main/kotlin/Application.kt"
        ));
        let keys: Vec<_> = app.definitions.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "direct#input",
                "modular#input",
                "impl#input",
                "mixed#input",
                "slot#input"
            ]
        );
        assert_eq!(app.aliases.len(), 2);
        assert_eq!(app.definitions[0].range.start.character, 18);
        let local = index(include_str!(
            "../fixtures/spike/factory/src/main/kotlin/Wiring.kt"
        ));
        assert_eq!(local.definitions.len(), 3);
    }

    #[test]
    fn unicode_and_multiline_calls_use_editor_coordinates() {
        let result = index("package lety.wiring.spike\nval only = direct(\n /*😀*/ \"ok\"\n)");
        let range = &result.definitions[0].range;
        assert_eq!(
            (range.start.line, range.start.character, range.end.character),
            (2, 8, 12)
        );
    }
}
