use openidea_plugin::indexing::{Alias, Anchor, Document, DocumentIndexer, Edges};
use openidea_plugin::{Error, Invocation, Plugin, Position, Range, register_plugin};

#[derive(Default)]
struct Wiring;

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

// Deliberately restricted to the spike fixture until host resolution is verified.
impl DocumentIndexer for Wiring {
    fn index(&mut self, doc: &Document) -> Edges {
        let mut edges = Edges::default();
        if doc.text.lines().next() != Some("package lety.wiring.spike") {
            return edges;
        }
        for (line, text) in doc.text.lines().enumerate() {
            let (key, token, marker) = match text {
                "fun direct(input: String) = input" => ("direct#input", "input", true),
                "fun choose(input: String) = input" => ("choose#input", "input", true),
                "fun chained(input: String) = input" => ("chained#input", "input", true),
                "fun mixed(input: String) = input" => {
                    edges.aliases.push(Alias {
                        prefix: "mixed#".into(),
                        target: "slot#".into(),
                    });
                    ("mixed#input", "input", true)
                }
                "val named = mixed(input = \"named\")" => ("mixed#input", "\"named\"", false),
                "val positional = mixed(\"positional\")" => ("slot#input", "\"positional\"", false),
                "fun modular(input: String) = input" => ("modular#input", "input", true),
                "val only = direct(\"application\")" => ("direct#input", "\"application\"", false),
                "val first = choose(\"first\")" => ("choose#input", "\"first\"", false),
                "val second = choose(\"second\")" => ("choose#input", "\"second\"", false),
                "val local = modular(\"factory\")" => ("modular#input", "\"factory\"", false),
                "val distant = modular(\"application\")" => {
                    ("modular#input", "\"application\"", false)
                }
                "val forwarded = chained(\"forwarded\")" => {
                    for (prefix, target) in [("chained#", "positional#"), ("positional#", "impl#")]
                    {
                        edges.aliases.push(Alias {
                            prefix: prefix.into(),
                            target: target.into(),
                        });
                    }
                    ("impl#input", "\"forwarded\"", false)
                }
                _ => continue,
            };
            // The spike matches only the ASCII lines above.
            let column = text.find(token).unwrap() as u32;
            let position = |character| Position {
                line: line as u32,
                character,
            };
            let anchor = Anchor {
                key: key.into(),
                range: Range {
                    start: position(column),
                    end: position(column + token.len() as u32),
                },
            };
            if marker {
                edges.markers.push(anchor);
            } else {
                edges.definitions.push(anchor);
            }
        }
        edges
    }
}

register_plugin!(Wiring, indexing);
