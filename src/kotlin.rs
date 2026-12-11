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

fn end(node: Node, src: &str) -> Position {
    let point = node.end_position();
    Position::new(
        point.row as u32,
        src[node.end_byte() - point.column..node.end_byte()]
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
    default: Option<(Position, &'a str)>,
    type_text: &'a str,
}
pub(super) struct Factory<'a> {
    pub(super) name: &'a str,
    path: &'a str,
    package: &'a str,
    pub(super) private: bool,
    pub(super) params: Vec<Parameter<'a>>,
}

pub(super) fn factories<'a>(root: Node, src: &'a str, path: &'a str) -> Vec<Factory<'a>> {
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
            let default = next.filter(|n| n.kind() == "=").and_then(|mut n| {
                loop {
                    n = n.next_sibling()?;
                    if !n.is_extra() {
                        return Some((start(n, src), text(n, src)));
                    }
                }
            });
            params.push(Parameter {
                name: text(id, src),
                position: start(id, src),
                type_text: param
                    .named_child(param.named_child_count().saturating_sub(1))
                    .filter(|n| n.id() != id.id())
                    .map(|n| text(n, src))
                    .unwrap_or(""),
                default,
            });
        }
        out.push(Factory {
            name: text(name, src),
            path,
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
    pub(super) call: String,
    pub(super) pos: Position,
    pub(super) label: String,
    pub(super) container: String,
    pub(super) rivals: Option<Rivals>,
}

/// A call that also fits other overloads by arity and names: for each argument, its range and the
/// parameter type it binds to in the chosen overload and in each rival.
pub(super) struct Rivals {
    pub(super) args: Vec<(Position, Position)>,
    pub(super) chosen: Vec<String>,
    pub(super) others: Vec<Vec<String>>,
}

const MAX_LABEL: usize = 48;

fn concise(expression: &str) -> String {
    let line = expression.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(body) = line.strip_prefix('{')
        && let Some((params, _)) = body.split_once("->")
    {
        let params = params.trim();
        return if params.is_empty() {
            "{ … }".into()
        } else {
            format!("{{ {params} -> … }}")
        };
    }
    if line.chars().count() > MAX_LABEL {
        let head: String = line.chars().take(MAX_LABEL - 1).collect();
        format!("{}…", head.trim_end())
    } else {
        line
    }
}

fn container(node: Node, src: &str, path: &str) -> String {
    let mut function = None;
    let mut class = None;
    let mut parent = node.parent();
    while let Some(n) = parent {
        match n.kind() {
            "function_declaration" if function.is_none() => {
                function = n.child_by_field_name("name").map(|n| text(n, src));
            }
            "class_declaration" | "object_declaration" | "companion_object" if class.is_none() => {
                class = Some(
                    n.child_by_field_name("name")
                        .map_or("Companion", |n| text(n, src)),
                );
            }
            _ => {}
        }
        parent = n.parent();
    }
    match (class, function) {
        (Some(c), Some(f)) => format!("{c}.{f}()"),
        (None, Some(f)) => format!("{f}()"),
        (Some(c), None) => c.into(),
        (None, None) => std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

fn bind<'a>(call: Node<'a>, src: &str, fun: &Factory) -> Option<Vec<(usize, Node<'a>)>> {
    let mut values = vec![None; fun.params.len()];
    let mut order = Vec::new();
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
            order.push(index);
        }
    }
    if let Some(lambda) = child(call, "annotated_lambda") {
        let last = fun.params.len().checked_sub(1)?;
        if values[last].replace(lambda).is_some() {
            return None;
        }
        order.push(last);
    }
    if fun
        .params
        .iter()
        .zip(&values)
        .any(|(p, v)| p.default.is_none() && v.is_none())
    {
        return None;
    }
    Some(order.into_iter().map(|i| (i, values[i].unwrap())).collect())
}

pub(super) fn collect(
    root: Node,
    src: &str,
    path: &str,
    fun: &Factory,
    slot: usize,
    overloads: &[Factory],
    out: &mut Vec<Target>,
) {
    let full = if fun.package.is_empty() {
        fun.name.to_owned()
    } else {
        format!("{}.{}", fun.package, fun.name)
    };
    let mut names = BTreeSet::new();
    let mut visible = package(root, src) == fun.package;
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
        }
    }
    if visible {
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
            && let Some(bound) = bind(node, src, fun)
            && let Some((target, pos, label, container)) =
                match bound.iter().find(|(i, _)| *i == slot) {
                    Some(&(_, value)) => Some((
                        path.to_owned(),
                        start(value, src),
                        concise(text(value, src)),
                        container(value, src, path),
                    )),
                    None => fun.params[slot].default.map(|(pos, value)| {
                        (
                            fun.path.to_owned(),
                            pos,
                            concise(value),
                            format!("{}()", fun.name),
                        )
                    }),
                }
        {
            let types = |f: &Factory, b: &[(usize, Node)]| {
                b.iter()
                    .map(|(i, _)| f.params[*i].type_text.to_owned())
                    .collect::<Vec<_>>()
            };
            let others = overloads
                .iter()
                .filter_map(|o| {
                    let b = bind(node, src, o)?;
                    (b.iter()
                        .map(|(_, n)| n.id())
                        .eq(bound.iter().map(|(_, n)| n.id())))
                    .then(|| types(o, &b))
                })
                .collect::<Vec<_>>();
            let rivals = (!others.is_empty()).then(|| Rivals {
                args: bound
                    .iter()
                    .map(|(_, n)| (start(*n, src), end(*n, src)))
                    .collect(),
                chosen: types(fun, &bound),
                others,
            });
            out.push(Target {
                rivals,
                path: target,
                call: path.into(),
                pos,
                label,
                container,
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
