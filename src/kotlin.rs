use openidea_plugin::Position;
use std::collections::BTreeSet;
use tree_sitter::Node;

fn child<'a>(parent: Node<'a>, kind: &str) -> Option<Node<'a>> {
    parent
        .named_children(&mut parent.walk())
        .find(|node| node.kind() == kind)
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn start(node: Node, src: &str) -> Position {
    let point = node.start_position();
    Position::new(
        point.row as u32,
        src[node.start_byte() - point.column..node.start_byte()]
            .encode_utf16()
            .count() as u32,
    )
}

fn package<'a>(root: Node, src: &'a str) -> &'a str {
    child(root, "package_header")
        .and_then(|n| child(n, "qualified_identifier"))
        .map(|n| text(n, src))
        .unwrap_or("")
}

pub(super) struct Parameter<'a> {
    pub(super) name: &'a str,
    pub(super) position: Position,
    optional: bool,
}
pub(super) struct Factory<'a> {
    pub(super) name: &'a str,
    package: &'a str,
    pub(super) private: bool,
    pub(super) params: Vec<Parameter<'a>>,
}

pub(super) fn factories<'a>(root: Node, src: &'a str) -> Vec<Factory<'a>> {
    let package = package(root, src);
    let mut out = Vec::new();
    for fun in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "function_declaration")
    {
        if fun.children(&mut fun.walk()).any(|n| n.kind() == ".") {
            continue;
        }
        let (Some(name), Some(list)) = (
            fun.child_by_field_name("name"),
            child(fun, "function_value_parameters"),
        ) else {
            continue;
        };
        let mut params = Vec::new();
        // Varargs require a different positional binding rule.
        if list.named_children(&mut list.walk()).any(|n| {
            n.kind() == "parameter_modifiers"
                && text(n, src).split_whitespace().any(|s| s == "vararg")
        }) {
            continue;
        }
        for param in list
            .named_children(&mut list.walk())
            .filter(|n| n.kind() == "parameter")
        {
            let Some(id) = child(param, "identifier") else {
                continue;
            };
            let mut next = param.next_sibling();
            while next.is_some_and(|n| n.is_extra()) {
                next = next.and_then(|n| n.next_sibling());
            }
            params.push(Parameter {
                name: text(id, src),
                position: start(id, src),
                optional: next.is_some_and(|n| n.kind() == "="),
            });
        }
        out.push(Factory {
            name: text(name, src),
            package,
            private: child(fun, "modifiers")
                .and_then(|n| child(n, "visibility_modifier"))
                .is_some_and(|n| text(n, src) == "private"),
            params,
        });
    }
    out
}

pub(super) struct Target {
    pub(super) path: String,
    pub(super) pos: Position,
    pub(super) label: String,
}

fn bind<'a>(call: Node<'a>, src: &str, fun: &Factory, slot: usize) -> Option<Node<'a>> {
    let mut values = vec![None; fun.params.len()];
    if let Some(args) = child(call, "value_arguments") {
        for (i, arg) in args
            .named_children(&mut args.walk())
            .filter(|n| n.kind() == "value_argument")
            .enumerate()
        {
            let mut parts = arg
                .named_children(&mut arg.walk())
                .filter(|n| !n.is_extra())
                .collect::<Vec<_>>();
            let value = parts.pop()?;
            let index = match parts.as_slice() {
                [] => i,
                [name] => fun.params.iter().position(|p| p.name == text(*name, src))?,
                _ => return None,
            };
            if values.get_mut(index)?.replace(value).is_some() {
                return None;
            }
        }
    }
    if let Some(lambda) = child(call, "annotated_lambda")
        && values.last_mut()?.replace(lambda).is_some()
    {
        return None;
    }
    if fun
        .params
        .iter()
        .zip(&values)
        .any(|(p, v)| !p.optional && v.is_none())
    {
        return None;
    }
    values[slot]
}

pub(super) fn collect(
    root: Node,
    src: &str,
    path: &str,
    fun: &Factory,
    slot: usize,
    out: &mut Vec<Target>,
) {
    let full = if fun.package.is_empty() {
        fun.name.to_owned()
    } else {
        format!("{}.{}", fun.package, fun.name)
    };
    let mut names = BTreeSet::new();
    let mut visible = package(root, src) == fun.package;
    let mut shadowed = false;
    for import in root
        .named_children(&mut root.walk())
        .filter(|n| n.kind() == "import")
    {
        let Some(q) = child(import, "qualified_identifier") else {
            continue;
        };
        let q = text(q, src);
        if import.children(&mut import.walk()).any(|n| n.kind() == "*") {
            visible |= q == fun.package;
            continue;
        }
        let short = child(import, "identifier")
            .map(|n| text(n, src))
            .unwrap_or_else(|| q.rsplit('.').next().unwrap_or(q));
        if q == full {
            names.insert(short);
        } else if short == fun.name {
            shadowed = true;
        }
    }
    if visible && !shadowed {
        names.insert(fun.name);
    }
    // Walk iteratively so nested expressions do not consume the Wasm stack.
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "call_expression"
            && let Some(callee) = node.named_child(0)
            && (callee.kind() == "identifier" && names.contains(text(callee, src))
                || callee.kind() == "navigation_expression" && text(callee, src) == full)
            && let Some(value) = bind(node, src, fun, slot)
        {
            out.push(Target {
                path: path.into(),
                pos: start(value, src),
                label: text(value, src)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(100)
                    .collect(),
            });
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}
